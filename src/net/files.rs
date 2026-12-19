//! File transfer: offer validation + safe destination planning, the sender
//! state machine, and the receiver state machine.
//!
//! Wire flow (after the TCP connection's first `file_offer` frame):
//!
//! ```text
//! sender                                  receiver
//!   file_offer {from, files, total_bytes} ->
//!                                         <- file_accept | file_reject {reason}
//!   (for each file)
//!   file_begin {index}                    ->
//!   binary chunk (tag 1, 256 KiB) ...     ->
//!   file_end {index}                      ->
//!                                         <- (nothing; receiver syncs + renames)
//!   batch_end                             ->
//!                                         <- batch_done
//! ```
//!
//! The receiver never trusts names for path construction without validation:
//! absolute paths, `..`/`.` components, NUL, and backslash traversal are
//! rejected; Windows-invalid characters and trailing spaces/dots are sanitized
//! to `_`/removed; depth and length are bounded.  Files are written to
//! `<dest>.mira-part`, flushed + `sync_all`ed, then atomically renamed into
//! place.  Existing files are never overwritten — `name (1).ext` style unique
//! names are allocated and first-level folders are never merged into.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::model::{FileMeta, LocalFile, Peer};
use crate::net::protocol::{
    friendly_frame_error, friendly_io_error, read_frame, write_binary, write_message, Message,
    FILE_CHUNK_SIZE, MAX_FILES_PER_BATCH, MAX_TOTAL_BYTES, TAG_BINARY,
};
use crate::net::{Direction, Engine, NetEvent, NoticeKind, Transfer, TransferStatus};

use super::engine::{
    ACCEPT_WAIT_TIMEOUT, APPROVAL_TIMEOUT, BATCH_DONE_TIMEOUT, CONNECT_TIMEOUT, PROGRESS_INTERVAL,
    TRANSFER_IDLE_TIMEOUT,
};

// ---------------------------------------------------------------------------
// Offer validation and incoming-name sanitizing
// ---------------------------------------------------------------------------

pub(crate) const MAX_DEPTH: usize = 24;
pub(crate) const MAX_COMPONENT_CHARS: usize = 180;
pub(crate) const MAX_COMPONENT_BYTES: usize = 240;
pub(crate) const MAX_REL_PATH_CHARS: usize = 1024;
pub(crate) const MAX_REL_PATH_BYTES: usize = 3000;
const MAX_OFFER_FILES: usize = MAX_FILES_PER_BATCH;

const WINDOWS_RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A validated file from an incoming offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlannedFile {
    /// Sanitized basename.
    pub name: String,
    /// Sanitized '/'-joined relative path.
    pub rel_path: String,
    pub components: Vec<String>,
    pub size: u64,
}

/// Sanitize one path component for cross-platform use.
///
/// * Windows-invalid characters `< > : " | ? *`, `/`, `\` and control chars
///   become `_`.
/// * Leading/trailing spaces and trailing dots are removed.
/// * `.` / `..` / empty results are rejected (`None`) and reserved DOS device
///   names (`CON`, `NUL`, `COM1`, ...) are prefixed with `_`.
/// * Over-long names are rejected (None) so the OS never sees a name it will
///   refuse; callers turn `None` into a friendly rejection reason.
pub(crate) fn sanitize_component(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\' => cleaned.push('_'),
            c if c.is_control() => cleaned.push('_'),
            c => cleaned.push(c),
        }
    }
    let trimmed = cleaned.trim();
    let trimmed = trimmed.trim_end_matches([' ', '.']);
    let trimmed = trimmed.trim_start_matches(' ');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let mut cleaned = trimmed.to_string();
    // Reserved device names are reserved with any extension too: "CON.txt".
    let stem = cleaned.split('.').next().unwrap_or("").trim_end();
    if WINDOWS_RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r)) {
        cleaned.insert(0, '_');
    }
    if cleaned.chars().count() > MAX_COMPONENT_CHARS || cleaned.len() > MAX_COMPONENT_BYTES {
        return None;
    }
    Some(cleaned)
}

/// Validate and normalize an incoming offer's file list.
///
/// Rejects (with a friendly Chinese reason) when:
/// * the list is empty or has more than 2000 entries;
/// * the declared total exceeds 1 TiB, overflows, or does not match the sum of
///   file sizes;
/// * any `rel_path` is absolute, contains NUL, a backslash, empty / `.` / `..`
///   components, too many levels, or components/names that are empty or
///   over-long after sanitization;
/// * any display `name` is empty.
///
/// Backslashes are treated as path separators first (`\` -> `/`), so
/// `..\evil` is rejected as a `..` traversal rather than silently accepted.
pub(crate) fn plan_offer(files: &[FileMeta], total_bytes: u64) -> Result<Vec<PlannedFile>, String> {
    if files.is_empty() {
        return Err("文件列表为空".to_string());
    }
    if files.len() > MAX_OFFER_FILES {
        return Err(format!("一次最多接收 {MAX_OFFER_FILES} 个文件"));
    }
    if total_bytes > MAX_TOTAL_BYTES {
        return Err("文件总大小超出可接收上限".to_string());
    }

    let mut sum: u64 = 0;
    let mut out = Vec::with_capacity(files.len());
    for meta in files {
        if meta.name.trim().is_empty() {
            return Err("文件名不能为空".to_string());
        }
        if meta.rel_path.is_empty() || meta.rel_path.len() > 4096 {
            return Err("文件路径无效".to_string());
        }
        if meta.rel_path.contains('\0') {
            return Err("文件路径包含非法字符".to_string());
        }
        let normalized = meta.rel_path.replace('\\', "/");
        if normalized.starts_with('/') {
            return Err("不允许使用绝对路径".to_string());
        }
        let raw_parts: Vec<&str> = normalized.split('/').collect();
        if raw_parts.len() > MAX_DEPTH {
            return Err(format!("文件目录层级过深（最多 {MAX_DEPTH} 层）"));
        }
        let mut components = Vec::with_capacity(raw_parts.len());
        for raw in raw_parts {
            if raw.is_empty() {
                return Err("文件路径包含空的目录名".to_string());
            }
            if raw == "." || raw == ".." {
                return Err("文件路径包含非法的目录".to_string());
            }
            let Some(clean) = sanitize_component(raw) else {
                let preview: String = raw.chars().take(32).collect();
                return Err(format!("文件名无效或过长：{preview}"));
            };
            if clean == "." || clean == ".." {
                return Err("文件路径包含非法的目录".to_string());
            }
            components.push(clean);
        }
        if components.is_empty() {
            return Err("文件路径无效".to_string());
        }
        let rel_path = components.join("/");
        if rel_path.chars().count() > MAX_REL_PATH_CHARS || rel_path.len() > MAX_REL_PATH_BYTES {
            return Err("文件路径过长".to_string());
        }
        let name = components.last().cloned().unwrap_or_default();
        sum = sum
            .checked_add(meta.size)
            .ok_or_else(|| "文件总大小溢出".to_string())?;
        if sum > MAX_TOTAL_BYTES {
            return Err("文件总大小超出可接收上限".to_string());
        }
        out.push(PlannedFile {
            name,
            rel_path,
            components,
            size: meta.size,
        });
    }
    if sum != total_bytes {
        return Err("文件总大小与文件列表不一致".to_string());
    }
    Ok(out)
}

fn planned_to_meta(files: &[PlannedFile]) -> Vec<FileMeta> {
    files
        .iter()
        .map(|f| FileMeta {
            name: f.name.clone(),
            rel_path: f.rel_path.clone(),
            size: f.size,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Destination planning: unique names, folder batches, in-flight reservations
// ---------------------------------------------------------------------------

/// Lowercase key used only inside the per-process reservation set.  Using
/// lowercase means two concurrent batches can never pick `A.txt` and `a.txt`
/// on a case-insensitive filesystem (macOS / Windows); on case-sensitive
/// filesystems it merely over-reserves a little.
fn reservation_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

fn lock_set(set: &StdMutex<HashSet<PathBuf>>) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
    set.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// "report.pdf" -> "report (1).pdf"; "README" -> "README (1)"; ".env" -> ".env (1)".
fn numbered_name(name: &str, n: u32) -> String {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    match path.extension() {
        Some(ext) => format!("{stem} ({n}).{}", ext.to_string_lossy()),
        None => format!("{name} ({n})"),
    }
}

/// Strip one trailing " (digits)" suffix so repeated renames don't stack.
fn strip_number_suffix(name: &str) -> String {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    let stripped = match stem.rfind(" (") {
        Some(pos) if stem.ends_with(')') && stem[pos + 2..stem.len() - 1].chars().all(|c| c.is_ascii_digit()) => {
            stem[..pos].to_string()
        }
        _ => stem,
    };
    match ext {
        Some(ext) => format!("{stripped}.{ext}"),
        None => stripped,
    }
}

/// Reservations for one incoming batch.  Every chosen top-level folder and
/// every target path is recorded in a shared, process-wide set while the batch
/// is in flight; dropping the guard removes them.
pub(crate) struct DestinationReservations {
    set: Arc<StdMutex<HashSet<PathBuf>>>,
    keys: Vec<PathBuf>,
}

impl DestinationReservations {
    fn new(set: Arc<StdMutex<HashSet<PathBuf>>>) -> Self {
        Self {
            set,
            keys: Vec::new(),
        }
    }

    fn is_reserved(&self, path: &Path) -> bool {
        lock_set(&self.set).contains(&reservation_key(path))
    }

    fn is_taken(&self, path: &Path) -> bool {
        path.exists() || self.is_reserved(path)
    }

    fn mark(&mut self, path: &Path) {
        let key = reservation_key(path);
        lock_set(&self.set).insert(key.clone());
        self.keys.push(key);
    }

    fn rekey(&mut self, old: &Path, new: &Path) {
        let old_key = reservation_key(old);
        let new_key = reservation_key(new);
        {
            let mut set = lock_set(&self.set);
            set.remove(&old_key);
            set.insert(new_key.clone());
        }
        self.keys.retain(|k| k != &old_key);
        self.keys.push(new_key);
    }

    /// Allocate a first-level folder for a folder-style batch: if `base`
    /// already exists (as a file or directory) or another in-flight batch
    /// reserved it, use `base (1)`, `base (2)`, ...; the chosen name is shared
    /// by every file under that top folder.
    fn reserve_top_dir(&mut self, download_dir: &Path, base: &str) -> PathBuf {
        for n in 0..=10_000u32 {
            let name = if n == 0 {
                base.to_string()
            } else {
                format!("{base} ({n})")
            };
            let candidate = download_dir.join(&name);
            if !self.is_taken(&candidate) {
                self.mark(&candidate);
                return candidate;
            }
        }
        let candidate = download_dir.join(format!("{base} (10001)"));
        self.mark(&candidate);
        candidate
    }

    /// Allocate a unique destination file path inside `parent`.
    fn reserve_file_path(&mut self, parent: &Path, name: &str) -> PathBuf {
        for n in 0..=10_000u32 {
            let candidate_name = if n == 0 {
                name.to_string()
            } else {
                numbered_name(name, n)
            };
            let candidate = parent.join(&candidate_name);
            if !self.is_taken(&candidate) {
                self.mark(&candidate);
                return candidate;
            }
        }
        let candidate = parent.join(numbered_name(name, 10_001));
        self.mark(&candidate);
        candidate
    }

    /// Re-check just before the atomic rename: if an external process created
    /// something at `target` meanwhile, allocate a fresh unique name (moving
    /// the reservation) so we still never overwrite a file.  Returns the path
    /// that is safe to rename into.
    fn commit_path(&mut self, target: &Path) -> PathBuf {
        if !target.exists() {
            return target.to_path_buf();
        }
        let parent = target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = target
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string());
        let base = strip_number_suffix(&name);
        for n in 1..=10_000u32 {
            let candidate = parent.join(numbered_name(&base, n));
            if candidate != target && !candidate.exists() && !self.is_reserved(&candidate) {
                self.rekey(target, &candidate);
                return candidate;
            }
        }
        let candidate = parent.join(numbered_name(&base, 10_001));
        self.rekey(target, &candidate);
        candidate
    }
}

impl Drop for DestinationReservations {
    fn drop(&mut self) {
        let mut set = lock_set(&self.set);
        for key in &self.keys {
            set.remove(key);
        }
    }
}

/// Result of planning destinations for one accepted incoming batch.
pub(crate) struct DestPlan {
    pub targets: Vec<PathBuf>,
    pub reserved: DestinationReservations,
}

/// Plan the exact destination of every file of an accepted batch:
/// * folder-style rel paths (`a/b.txt`, depth > 1) get a unique top folder if
///   the original first-level name already exists — the whole batch shares it;
/// * plain files are saved straight into `download_dir`;
/// * existing files/reservations are never overwritten (`name (1).ext`);
/// * duplicate names within the batch are also made unique.
///
/// Called *after* the user accepted but *before* the `file_accept` reply, so
/// the returned reservations are held for the whole receive loop.
pub(crate) fn plan_destinations(
    download_dir: &Path,
    files: &[PlannedFile],
    shared: Arc<StdMutex<HashSet<PathBuf>>>,
) -> Result<DestPlan, String> {
    if let Err(err) = std::fs::create_dir_all(download_dir) {
        return Err(format!(
            "无法创建保存目录 {}：{}",
            download_dir.display(),
            friendly_io_error(&err)
        ));
    }
    let mut guard = DestinationReservations::new(shared);
    let mut top_dirs: HashMap<String, PathBuf> = HashMap::new();
    for file in files {
        if file.components.len() > 1 {
            let top = &file.components[0];
            if !top_dirs.contains_key(top) {
                let chosen = guard.reserve_top_dir(download_dir, top);
                top_dirs.insert(top.clone(), chosen);
            }
        }
    }
    let mut file_target_keys: HashSet<PathBuf> = HashSet::new();
    let mut targets = Vec::with_capacity(files.len());
    for file in files {
        let parent = if file.components.len() > 1 {
            let mut path = top_dirs[&file.components[0]].clone();
            for comp in &file.components[1..file.components.len() - 1] {
                path.push(comp);
            }
            path
        } else {
            download_dir.to_path_buf()
        };
        // Walk ancestors between the download dir and the parent and refuse a
        // path that would collide with an existing file / a target of this
        // batch (e.g. files "Top/a" and "Top/a/b" in the same offer).
        if file.components.len() > 2 {
            let mut ancestor = parent.as_path();
            while ancestor != download_dir {
                let key = reservation_key(ancestor);
                let own_top = top_dirs.values().any(|dir| dir.as_path() == ancestor);
                if file_target_keys.contains(&key)
                    || (guard.is_reserved(ancestor) && !own_top)
                    || (ancestor.exists() && !ancestor.is_dir())
                {
                    return Err(format!(
                        "目标路径与已有文件或目录冲突：{}",
                        ancestor.display()
                    ));
                }
                match ancestor.parent() {
                    Some(next) if next.starts_with(download_dir) => ancestor = next,
                    _ => break,
                }
            }
        }
        let name = file
            .components
            .last()
            .map(String::as_str)
            .unwrap_or("file");
        let target = guard.reserve_file_path(&parent, name);
        file_target_keys.insert(reservation_key(&target));
        targets.push(target);
    }
    Ok(DestPlan {
        targets,
        reserved: guard,
    })
}

fn part_path_for(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".mira-part");
    PathBuf::from(os)
}

// ---------------------------------------------------------------------------
// Sender
// ---------------------------------------------------------------------------

struct SendCtx {
    id: u64,
    peer_name: String,
    files: Vec<FileMeta>,
    total_bytes: u64,
}

impl SendCtx {
    fn event(
        &self,
        status: TransferStatus,
        bytes_done: u64,
        current_file: Option<String>,
        error: Option<String>,
    ) -> Transfer {
        Transfer {
            id: self.id,
            direction: Direction::Send,
            peer_name: self.peer_name.clone(),
            files: self.files.clone(),
            total_bytes: self.total_bytes,
            bytes_done,
            status,
            current_file,
            saved_paths: Vec::new(),
            error,
        }
    }
}

enum SendEnd {
    Completed,
    Declined { reason: Option<String> },
    Failed { bytes_done: u64, error: String },
}

/// Queue worker for `NetCommand::SendFiles`: connect, offer, wait for the
/// receiver's decision (up to 60 s on their side), stream every file in
/// 256 KiB binary chunks, then wait for `batch_done`.  Exactly one terminal
/// `Transfer` event (`Completed` / `Declined` / `Failed`) is always emitted.
pub(crate) async fn send_files(engine: Arc<Engine>, to: SocketAddr, local_files: Vec<LocalFile>) {
    let peer_name = engine.peer_name_for_addr(to);
    let id = engine.next_id();
    let files: Vec<FileMeta> = local_files.iter().map(|f| f.meta.clone()).collect();

    let total = match local_files
        .iter()
        .try_fold(0u64, |acc, file| acc.checked_add(file.meta.size))
    {
        Some(total) => total,
        None => {
            let ctx = SendCtx {
                id,
                peer_name,
                files,
                total_bytes: 0,
            };
            engine.emit(NetEvent::Transfer(ctx.event(
                TransferStatus::Failed,
                0,
                None,
                Some("文件总大小过大，无法发送".to_string()),
            )));
            return;
        }
    };
    let ctx = SendCtx {
        id,
        peer_name,
        files,
        total_bytes: total,
    };

    if local_files.is_empty() {
        engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Failed,
            0,
            None,
            Some("没有选择要发送的文件".to_string()),
        )));
        return;
    }
    if local_files.len() > MAX_FILES_PER_BATCH {
        engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Failed,
            0,
            None,
            Some(format!("一次最多发送 {MAX_FILES_PER_BATCH} 个文件")),
        )));
        return;
    }
    if total > MAX_TOTAL_BYTES {
        engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Failed,
            0,
            None,
            Some("文件总大小超出可发送上限".to_string()),
        )));
        return;
    }

    let end = send_files_run(&engine, to, &ctx, &local_files).await;
    match end {
        SendEnd::Completed => engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Completed,
            ctx.total_bytes,
            None,
            None,
        ))),
        SendEnd::Declined { reason } => engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Declined,
            0,
            None,
            reason,
        ))),
        SendEnd::Failed { bytes_done, error } => engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Failed,
            bytes_done,
            None,
            Some(error),
        ))),
    }
}

async fn send_files_run(
    engine: &Arc<Engine>,
    to: SocketAddr,
    ctx: &SendCtx,
    local_files: &[LocalFile],
) -> SendEnd {
    // ---- connect (15 s timeout) ----
    let mut stream = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(to)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            return SendEnd::Failed {
                bytes_done: 0,
                error: format!("无法连接到对方设备：{}", friendly_io_error(&err)),
            };
        }
        Err(_) => {
            return SendEnd::Failed {
                bytes_done: 0,
                error: "连接对方设备超时，请确认对方在线且防火墙允许 Mira 通信".to_string(),
            };
        }
    };
    let _ = stream.set_nodelay(true);

    // ---- offer ----
    let offer = Message::FileOffer {
        from: engine.from_info(),
        files: ctx.files.clone(),
        total_bytes: ctx.total_bytes,
    };
    if let Err(err) = write_message(&mut stream, &offer).await {
        return SendEnd::Failed {
            bytes_done: 0,
            error: format!("发送文件请求失败：{}", friendly_frame_error(&err)),
        };
    }

    // ---- wait for accept / reject (receiver may wait up to 60 s for a user) ----
    let reply = match tokio::time::timeout(ACCEPT_WAIT_TIMEOUT, read_frame(&mut stream)).await {
        Ok(Ok(frame)) => frame,
        Ok(Err(err)) => {
            return SendEnd::Failed {
                bytes_done: 0,
                error: format!("等待对方确认时连接中断：{}", friendly_frame_error(&err)),
            };
        }
        Err(_) => {
            return SendEnd::Failed {
                bytes_done: 0,
                error: "等待对方确认接收超时".to_string(),
            };
        }
    };
    match reply.message() {
        Ok(Message::FileAccept) => {}
        Ok(Message::FileReject { reason }) => {
            return SendEnd::Declined {
                reason: Some(reason.unwrap_or_else(|| "对方已拒绝接收".to_string())),
            };
        }
        Ok(_) => {
            return SendEnd::Failed {
                bytes_done: 0,
                error: "对方返回了意外的响应".to_string(),
            };
        }
        Err(err) => {
            return SendEnd::Failed {
                bytes_done: 0,
                error: format!("对方返回了无效的响应：{err}"),
            };
        }
    }

    // Accepted: Active is emitted only now, matching the UI contract.
    engine.emit(NetEvent::Transfer(ctx.event(
        TransferStatus::Active,
        0,
        None,
        None,
    )));

    // ---- stream each file: file_begin, 256 KiB binary chunks, file_end ----
    let mut buf = vec![0u8; FILE_CHUNK_SIZE];
    let mut bytes_done: u64 = 0;
    let mut last_progress = Instant::now();

    for (index, local) in local_files.iter().enumerate() {
        // Open before announcing the file so a local read failure aborts before
        // the receiver creates a temp file for it.
        let mut file = match tokio::fs::File::open(&local.path).await {
            Ok(file) => file,
            Err(err) => {
                return SendEnd::Failed {
                    bytes_done,
                    error: format!(
                        "无法读取文件“{}”：{}",
                        local.meta.name,
                        friendly_io_error(&err)
                    ),
                };
            }
        };
        if let Err(err) = write_message(&mut stream, &Message::FileBegin { index }).await {
            return SendEnd::Failed {
                bytes_done,
                error: format!("发送失败：{}", friendly_frame_error(&err)),
            };
        }

        let expected = local.meta.size;
        let mut sent_this: u64 = 0;
        let mut read_error: Option<String> = None;
        loop {
            let remaining = expected.saturating_sub(sent_this);
            if remaining == 0 {
                // Probe one byte so a file that grew mid-transfer is reported
                // instead of silently sending a truncated prefix.
                let mut probe = [0u8; 1];
                match file.read(&mut probe).await {
                    Ok(0) => {}
                    Ok(_) => {
                        read_error = Some(format!(
                            "文件“{}”在发送过程中发生了变化，请重试",
                            local.meta.name
                        ));
                    }
                    Err(err) => {
                        read_error = Some(format!(
                            "读取文件“{}”失败：{}",
                            local.meta.name,
                            friendly_io_error(&err)
                        ));
                    }
                }
                break;
            }
            let want = remaining.min(FILE_CHUNK_SIZE as u64) as usize;
            let n = match file.read(&mut buf[..want]).await {
                Ok(0) => {
                    read_error = Some(format!(
                        "文件“{}”在发送过程中被修改或截断，请重试",
                        local.meta.name
                    ));
                    break;
                }
                Ok(n) => n,
                Err(err) => {
                    read_error = Some(format!(
                        "读取文件“{}”失败：{}",
                        local.meta.name,
                        friendly_io_error(&err)
                    ));
                    break;
                }
            };
            if let Err(err) = write_binary(&mut stream, &buf[..n]).await {
                return SendEnd::Failed {
                    bytes_done,
                    error: format!("发送中断：{}", friendly_frame_error(&err)),
                };
            }
            sent_this += n as u64;
            bytes_done += n as u64;
            if last_progress.elapsed() >= PROGRESS_INTERVAL {
                last_progress = Instant::now();
                engine.emit(NetEvent::Transfer(ctx.event(
                    TransferStatus::Active,
                    bytes_done,
                    Some(local.meta.name.clone()),
                    None,
                )));
            }
        }
        if let Some(error) = read_error {
            return SendEnd::Failed { bytes_done, error };
        }
        if let Err(err) = write_message(&mut stream, &Message::FileEnd { index }).await {
            return SendEnd::Failed {
                bytes_done,
                error: format!("发送失败：{}", friendly_frame_error(&err)),
            };
        }
        // Always report at a file boundary (covers batches of tiny files too).
        last_progress = Instant::now();
        engine.emit(NetEvent::Transfer(ctx.event(
            TransferStatus::Active,
            bytes_done,
            Some(local.meta.name.clone()),
            None,
        )));
    }

    // ---- finish: batch_end, wait for batch_done ----
    if let Err(err) = write_message(&mut stream, &Message::BatchEnd).await {
        return SendEnd::Failed {
            bytes_done,
            error: format!("发送完成通知失败：{}", friendly_frame_error(&err)),
        };
    }
    match tokio::time::timeout(BATCH_DONE_TIMEOUT, read_frame(&mut stream)).await {
        Ok(Ok(frame)) => match frame.message() {
            Ok(Message::BatchDone) => SendEnd::Completed,
            Ok(Message::FileReject { reason }) => SendEnd::Failed {
                bytes_done,
                error: reason.unwrap_or_else(|| "对方未能保存文件".to_string()),
            },
            Ok(_) => SendEnd::Failed {
                bytes_done,
                error: "对方返回了意外的响应".to_string(),
            },
            Err(err) => SendEnd::Failed {
                bytes_done,
                error: format!("对方返回了无效的响应：{err}"),
            },
        },
        Ok(Err(err)) => SendEnd::Failed {
            bytes_done,
            error: format!(
                "等待对方确认完成时连接中断：{}",
                friendly_frame_error(&err)
            ),
        },
        Err(_) => SendEnd::Failed {
            bytes_done,
            error: "等待对方确认传输完成超时".to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// Receiver
// ---------------------------------------------------------------------------

/// Entry point for an incoming `file_offer` frame (the connection's first
/// frame).  Validates the offer, asks the UI via `IncomingFileOffer`, waits up
/// to 60 s for `Respond`, then receives files or sends `file_reject`.
pub(crate) async fn handle_file_offer(
    engine: Arc<Engine>,
    mut stream: TcpStream,
    remote: SocketAddr,
    from: super::protocol::FromInfo,
    files: Vec<FileMeta>,
    total_bytes: u64,
) {
    if !from.is_valid() {
        let _ = write_message(
            &mut stream,
            &Message::FileReject {
                reason: Some("对方设备信息无效，已拒绝接收".to_string()),
            },
        )
        .await;
        return;
    }
    let peer = engine.peer_for_from(&from, remote);

    // Validate + sanitize before showing anything to the user.  Malicious
    // traversal / oversized offers never reach the UI and never touch disk.
    let planned = match plan_offer(&files, total_bytes) {
        Ok(planned) => planned,
        Err(reason) => {
            let _ = write_message(
                &mut stream,
                &Message::FileReject {
                    reason: Some(reason),
                },
            )
            .await;
            return;
        }
    };
    let normalized = planned_to_meta(&planned);
    let total: u64 = planned.iter().map(|file| file.size).sum();

    let (request_id, rx) = engine.register_request();
    engine.emit(NetEvent::IncomingFileOffer {
        request_id,
        from: peer.clone(),
        files: normalized.clone(),
        total_bytes: total,
    });

    match engine.await_response(request_id, rx, APPROVAL_TIMEOUT).await {
        Some(true) => {}
        Some(false) => {
            let _ = write_message(
                &mut stream,
                &Message::FileReject {
                    reason: Some("对方已拒绝接收".to_string()),
                },
            )
            .await;
            return;
        }
        None => {
            let _ = write_message(
                &mut stream,
                &Message::FileReject {
                    reason: Some("对方未在限定时间内确认".to_string()),
                },
            )
            .await;
            engine.emit(NetEvent::Notice {
                kind: NoticeKind::Info,
                text: format!("来自 {} 的文件接收请求已超时，已自动拒绝", peer.name),
            });
            return;
        }
    }

    if let Err(err) = write_message(&mut stream, &Message::FileAccept).await {
        // The sender disappeared between offering and accepting: report the
        // transfer as failed rather than leaving a dangling Active entry.
        engine.emit(NetEvent::Transfer(Transfer {
            id: request_id,
            direction: Direction::Receive,
            peer_name: peer.name.clone(),
            files: normalized,
            total_bytes: total,
            bytes_done: 0,
            status: TransferStatus::Failed,
            current_file: None,
            saved_paths: Vec::new(),
            error: Some(format!("无法回复对方：{}", friendly_frame_error(&err))),
        }));
        return;
    }

    receive_files(
        engine,
        stream,
        request_id,
        &peer,
        planned,
        normalized,
        total,
    )
    .await;
}

/// Receive the accepted batch.  Always emits exactly one terminal `Transfer`
/// event (Completed or Failed).  A failure cleans up the current `.mira-part`
/// temp file; already-committed files are kept.  Destination reservations are
/// held for the duration of the batch and released on return.
async fn receive_files(
    engine: Arc<Engine>,
    mut stream: TcpStream,
    transfer_id: u64,
    peer: &Peer,
    planned: Vec<PlannedFile>,
    normalized: Vec<FileMeta>,
    total_bytes: u64,
) {
    let base = |status: TransferStatus,
                bytes_done: u64,
                current_file: Option<String>,
                saved_paths: Vec<PathBuf>,
                error: Option<String>| Transfer {
        id: transfer_id,
        direction: Direction::Receive,
        peer_name: peer.name.clone(),
        files: normalized.clone(),
        total_bytes,
        bytes_done,
        status,
        current_file,
        saved_paths,
        error,
    };

    engine.emit(NetEvent::Transfer(base(
        TransferStatus::Active,
        0,
        None,
        Vec::new(),
        None,
    )));

    // Plan + reserve every destination BEFORE reading file data.
    let DestPlan {
        targets,
        mut reserved,
    } = match plan_destinations(&engine.download_dir, &planned, engine.reserved_paths.clone()) {
        Ok(plan) => plan,
        Err(error) => {
            let _ = write_message(
                &mut stream,
                &Message::FileReject {
                    reason: Some(error.clone()),
                },
            )
            .await;
            engine.emit(NetEvent::Transfer(base(
                TransferStatus::Failed,
                0,
                None,
                Vec::new(),
                Some(error),
            )));
            return;
        }
    };

    let mut cur_file: Option<tokio::fs::File> = None;
    let mut cur_part: Option<PathBuf> = None;
    let mut cur_target: Option<PathBuf> = None;
    let mut cur_index: usize = 0;
    let mut cur_written: u64 = 0;
    let mut next_index: usize = 0;
    let mut bytes_done: u64 = 0;
    let mut saved_paths: Vec<PathBuf> = Vec::new();
    let mut last_progress = Instant::now();

    // Cleanup + emit Failed + return.  Resolves `cur_file` / `cur_part` /
    // `bytes_done` / `base` / `engine` at the call site.
    macro_rules! fail_transfer {
        ($msg:expr) => {{
            let message: String = $msg;
            drop(cur_file.take());
            if let Some(part) = cur_part.take() {
                let _ = tokio::fs::remove_file(&part).await;
            }
            engine.emit(NetEvent::Transfer(base(
                TransferStatus::Failed,
                bytes_done,
                None,
                Vec::new(),
                Some(message),
            )));
            return;
        }};
    }

    loop {
        let frame = match tokio::time::timeout(TRANSFER_IDLE_TIMEOUT, read_frame(&mut stream)).await
        {
            Ok(Ok(frame)) => frame,
            Ok(Err(err)) => {
                fail_transfer!(format!(
                    "与发送方的连接中断：{}",
                    friendly_frame_error(&err)
                ))
            }
            Err(_) => fail_transfer!("接收文件超时，传输已中止".to_string()),
        };

        if frame.tag == TAG_BINARY {
            // ---- binary chunk for the current file ----
            let file = match cur_file.as_mut() {
                Some(file) => file,
                None => fail_transfer!("收到意外的文件数据".to_string()),
            };
            let expected = planned.get(cur_index).map(|file| file.size).unwrap_or(0);
            let payload = &frame.payload;
            if cur_written.saturating_add(payload.len() as u64) > expected {
                fail_transfer!(format!(
                    "文件“{}”的数据超出声明大小，接收已中止",
                    planned
                        .get(cur_index)
                        .map(|file| file.name.as_str())
                        .unwrap_or("未知文件")
                ));
            }
            if let Err(err) = file.write_all(payload).await {
                fail_transfer!(format!("写入文件失败：{}", friendly_io_error(&err)));
            }
            cur_written += payload.len() as u64;
            bytes_done += payload.len() as u64;
            if last_progress.elapsed() >= PROGRESS_INTERVAL {
                last_progress = Instant::now();
                let current = planned.get(cur_index).map(|file| file.name.clone());
                engine.emit(NetEvent::Transfer(base(
                    TransferStatus::Active,
                    bytes_done,
                    current,
                    Vec::new(),
                    None,
                )));
            }
            continue;
        }

        // ---- JSON control messages ----
        let message = match frame.message() {
            Ok(message) => message,
            Err(err) => fail_transfer!(format!("对方发送了无效的消息：{err}")),
        };
        match message {
            Message::FileBegin { index } => {
                if cur_file.is_some() {
                    fail_transfer!("协议错误：上一个文件尚未结束".to_string());
                }
                if index != next_index || index >= planned.len() {
                    fail_transfer!("协议错误：文件序号不正确".to_string());
                }
                let target = targets[index].clone();
                let Some(parent) = target.parent() else {
                    fail_transfer!("无法确定保存位置".to_string());
                };
                if let Err(err) = tokio::fs::create_dir_all(parent).await {
                    fail_transfer!(format!("无法创建保存目录：{}", friendly_io_error(&err)));
                }
                let part = part_path_for(&target);
                match tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&part)
                    .await
                {
                    Ok(file) => {
                        cur_file = Some(file);
                        cur_part = Some(part);
                        cur_target = Some(target);
                        cur_index = index;
                        cur_written = 0;
                    }
                    Err(err) => {
                        fail_transfer!(format!("无法创建临时文件：{}", friendly_io_error(&err)))
                    }
                }
                last_progress = Instant::now();
                engine.emit(NetEvent::Transfer(base(
                    TransferStatus::Active,
                    bytes_done,
                    Some(planned[index].name.clone()),
                    Vec::new(),
                    None,
                )));
            }
            Message::FileEnd { index } => {
                if cur_file.is_none() || cur_index != index || index != next_index {
                    fail_transfer!("协议错误：文件结束消息不匹配".to_string());
                }
                let expected = planned[index].size;
                if cur_written != expected {
                    fail_transfer!(format!(
                        "文件“{}”的大小与声明不一致，接收已中止",
                        planned[index].name
                    ));
                }
                // Flush + fsync before the atomic rename so a crash never
                // leaves a half-written file under the final name.
                let mut flush_error: Option<std::io::Error> = None;
                if let Some(file) = cur_file.as_mut() {
                    if let Err(err) = file.flush().await {
                        flush_error = Some(err);
                    } else if let Err(err) = file.sync_all().await {
                        flush_error = Some(err);
                    }
                }
                if let Some(err) = flush_error {
                    fail_transfer!(format!("保存文件失败：{}", friendly_io_error(&err)));
                }
                drop(cur_file.take());
                let part = cur_part.take().unwrap_or_default();
                let raw_target = cur_target.take().unwrap_or_default();
                // Never overwrite: if something appeared at the target since
                // planning, allocate a fresh unique name right now.
                let target = reserved.commit_path(&raw_target);
                if let Err(err) = tokio::fs::rename(&part, &target).await {
                    let _ = tokio::fs::remove_file(&part).await;
                    fail_transfer!(format!("保存文件失败：{}", friendly_io_error(&err)));
                }
                saved_paths.push(target);
                next_index += 1;
                cur_written = 0;
                last_progress = Instant::now();
                engine.emit(NetEvent::Transfer(base(
                    TransferStatus::Active,
                    bytes_done,
                    None,
                    Vec::new(),
                    None,
                )));
            }
            Message::BatchEnd => {
                if cur_file.is_some() || next_index != planned.len() {
                    fail_transfer!("协议错误：传输提前结束".to_string());
                }
                if bytes_done != total_bytes {
                    fail_transfer!("传输的数据量与声明不一致，接收已中止".to_string());
                }
                // Files are all committed and synced.  Confirm to the sender
                // (best effort: even if the confirmation write fails the files
                // are safely on disk, so report Completed regardless).
                let _ = write_message(&mut stream, &Message::BatchDone).await;
                engine.emit(NetEvent::Transfer(base(
                    TransferStatus::Completed,
                    total_bytes,
                    None,
                    saved_paths.clone(),
                    None,
                )));
                return;
            }
            _ => fail_transfer!("协议错误：收到意外的控制消息".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(rel: &str, size: u64) -> FileMeta {
        let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
        FileMeta {
            name,
            rel_path: rel.to_string(),
            size,
        }
    }

    #[test]
    fn sanitize_components() {
        assert_eq!(sanitize_component("normal.txt").unwrap(), "normal.txt");
        assert_eq!(sanitize_component("a:b?.txt").unwrap(), "a_b_.txt");
        assert_eq!(sanitize_component("  spaced . ").unwrap(), "spaced");
        assert_eq!(sanitize_component("...").is_none(), true);
        assert_eq!(sanitize_component(" . ").is_none(), true);
        assert_eq!(sanitize_component("..").is_none(), true);
        assert_eq!(sanitize_component(".env").unwrap(), ".env");
        assert_eq!(sanitize_component("con.txt").unwrap(), "_con.txt");
        assert_eq!(sanitize_component("CON").unwrap(), "_CON");
        assert_eq!(sanitize_component("a\u{0007}b").unwrap(), "a_b");
        assert_eq!(sanitize_component(&"x".repeat(181)).is_none(), true);
        // "NUL " trims to "NUL" then gets prefixed.
        assert_eq!(sanitize_component("NUL ").unwrap(), "_NUL");
    }

    #[test]
    fn plan_offer_rejects_traversal_and_bad_lists() {
        let ok = vec![meta("docs/a.txt", 3), meta("b.txt", 2)];
        let planned = plan_offer(&ok, 5).unwrap();
        assert_eq!(planned[0].components, vec!["docs", "a.txt"]);
        assert_eq!(planned[0].rel_path, "docs/a.txt");
        assert_eq!(planned[1].name, "b.txt");

        for (rel, total) in [
            ("../x", 0u64),
            ("/etc/passwd", 0),
            ("a/../../b", 0),
            ("..\\evil", 0),
            ("a\\..\\..\\b", 0),
            ("a//b", 0),
            ("a/./b", 0),
            ("a/\0b", 0),
            ("", 0),
            ("a/", 0),
            ("/", 0),
        ] {
            let files = vec![meta(rel, 0)];
            assert!(
                plan_offer(&files, total).is_err(),
                "expected rejection for {rel:?}"
            );
        }
        // Empty list and count limits.
        assert!(plan_offer(&[], 0).is_err());
        let many: Vec<FileMeta> = (0..2001).map(|i| meta(&format!("f{i}"), 0)).collect();
        assert!(plan_offer(&many, 0).is_err());
        // Total mismatch / overflow / over-limit.
        assert!(plan_offer(&[meta("a", 4)], 5).is_err());
        assert!(plan_offer(&[meta("a", u64::MAX), meta("b", 2)], u64::MAX).is_err());
        assert!(plan_offer(&[meta("a", MAX_TOTAL_BYTES + 1)], MAX_TOTAL_BYTES + 1).is_err());
        // Empty display name.
        let mut bad = meta("a", 0);
        bad.name = "   ".into();
        assert!(plan_offer(&[bad], 0).is_err());
        // Depth limit.
        let deep = vec![meta(&vec!["d"; 25].join("/"), 0)];
        assert!(plan_offer(&deep, 0).is_err());
    }

    #[test]
    fn plan_offer_sanitizes_windows_invalid_and_ignores_display_name() {
        let mut evil_display = meta("safe/file.txt", 1);
        evil_display.name = "../../etc/passwd".into();
        let planned = plan_offer(&[evil_display], 1).unwrap();
        assert_eq!(planned[0].rel_path, "safe/file.txt");
        assert_eq!(planned[0].name, "file.txt");

        let planned = plan_offer(&[meta("folder/bad:name?.txt", 0)], 0).unwrap();
        assert_eq!(planned[0].rel_path, "folder/bad_name_.txt");
        assert_eq!(planned[0].name, "bad_name_.txt");
    }

    #[test]
    fn numbered_names() {
        assert_eq!(numbered_name("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered_name("README", 2), "README (2)");
        assert_eq!(numbered_name(".env", 1), ".env (1)");
        assert_eq!(numbered_name("archive.tar.gz", 3), "archive.tar (3).gz");
        assert_eq!(strip_number_suffix("report (1).pdf"), "report.pdf");
        assert_eq!(strip_number_suffix("archive.tar (2).gz"), "archive.tar.gz");
        assert_eq!(strip_number_suffix("README"), "README");
    }

    #[test]
    fn destination_planning_uniqueness_and_folder_batches() {
        let root = std::env::temp_dir().join(format!(
            "mira-files-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("report.pdf"), b"old").unwrap();
        std::fs::create_dir_all(root.join("Photos")).unwrap();

        let planned = plan_offer(
            &[
                meta("report.pdf", 3),
                meta("Photos/a.jpg", 1),
                meta("Photos/sub/b.jpg", 2),
                meta("Notes", 0),
                meta("Notes", 0),
            ],
            6,
        )
        .unwrap();
        let shared = Arc::new(StdMutex::new(HashSet::new()));
        let plan = plan_destinations(&root, &planned, shared.clone()).unwrap();
        let names: Vec<String> = plan
            .targets
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            names,
            vec![
                "report (1).pdf",
                "Photos (1)/a.jpg",
                "Photos (1)/sub/b.jpg",
                "Notes",
                "Notes (1)",
            ]
        );

        // A second concurrent batch must not reuse the same targets while the
        // first plan is alive; top folder becomes "Photos (2)".
        let planned2 = plan_offer(&[meta("Photos/x.jpg", 1), meta("report.pdf", 3)], 4).unwrap();
        let plan2 = plan_destinations(&root, &planned2, shared).unwrap();
        let names2: Vec<String> = plan2
            .targets
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(names2, vec!["Photos (2)/x.jpg", "report (2).pdf"]);

        drop(plan2);
        drop(plan);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_path_avoids_external_creation() {
        let root = std::env::temp_dir().join(format!(
            "mira-files-commit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let planned = plan_offer(&[meta("a.txt", 1)], 1).unwrap();
        let shared = Arc::new(StdMutex::new(HashSet::new()));
        let mut plan = plan_destinations(&root, &planned, shared).unwrap();
        let target = plan.targets[0].clone();
        assert_eq!(target.file_name().unwrap(), "a.txt");
        // An external process creates a.txt after planning.
        std::fs::write(&target, b"external").unwrap();
        let commit = plan.reserved.commit_path(&target);
        assert_eq!(commit.file_name().unwrap(), "a (1).txt");
        assert!(!commit.exists());
        drop(plan);
        let _ = std::fs::remove_dir_all(&root);
    }
}
