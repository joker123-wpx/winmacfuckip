//! A small set of hand-drawn 24px line icons so the app has one consistent,
//! dependency-free visual voice (no emoji or icon-font mismatches across OSes).

use eframe::egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Shape, Stroke};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Swap,
    Screen,
    Sliders,
    Plus,
    Close,
    Check,
    ArrowRight,
    ArrowLeft,
    ArrowUp,
    ArrowDown,
    ChevronDown,
    ChevronRight,
    Folder,
    File,
    Play,
    Fullscreen,
    Collapse,
    Stop,
    Minus,
    Square,
    Restore,
    Laptop,
    Windows,
    Copy,
    Eye,
    Lock,
    Info,
    Warning,
}

pub fn paint(painter: &Painter, icon: Icon, rect: Rect, color: Color32, stroke_px: f32) {
    let s = rect.width().min(rect.height()) / 24.0;
    let ox = rect.center().x - 12.0 * s;
    let oy = rect.center().y - 12.0 * s;
    let p = |x: f32, y: f32| pos2(ox + x * s, oy + y * s);
    let stroke = Stroke::new(stroke_px, color);
    let line = |pts: &[(f32, f32)]| {
        let points: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        painter.add(Shape::line(points, stroke));
    };
    let seg = |x1: f32, y1: f32, x2: f32, y2: f32| {
        painter.line_segment([p(x1, y1), p(x2, y2)], stroke);
    };
    let poly = |pts: &[(f32, f32)], fill: Color32| {
        let points: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        painter.add(Shape::convex_polygon(points, fill, Stroke::NONE));
    };
    let circle = |cx: f32, cy: f32, r: f32, fill: bool| {
        if fill {
            painter.circle_filled(p(cx, cy), r * s, color);
        } else {
            painter.circle_stroke(p(cx, cy), r * s, stroke);
        }
    };

    match icon {
        Icon::Swap => {
            line(&[(4.0, 8.0), (20.0, 8.0)]);
            line(&[(16.0, 4.0), (20.0, 8.0), (16.0, 12.0)]);
            line(&[(20.0, 16.0), (4.0, 16.0)]);
            line(&[(8.0, 12.0), (4.0, 16.0), (8.0, 20.0)]);
        }
        Icon::Screen => {
            painter.rect_stroke(
                Rect::from_min_max(p(3.0, 4.0), p(21.0, 17.0)),
                2.5 * s,
                stroke,
                eframe::egui::StrokeKind::Middle,
            );
            line(&[(9.0, 21.0), (15.0, 21.0)]);
            seg(12.0, 17.0, 12.0, 21.0);
        }
        Icon::Sliders => {
            seg(3.0, 7.0, 21.0, 7.0);
            seg(3.0, 12.0, 21.0, 12.5);
            seg(3.0, 17.5, 21.0, 17.5);
            circle(9.0, 7.0, 2.6, true);
            circle(15.5, 12.0, 2.6, true);
            circle(7.5, 17.5, 2.6, true);
        }
        Icon::Plus => {
            seg(12.0, 5.0, 12.0, 19.0);
            seg(5.0, 12.0, 19.0, 12.0);
        }
        Icon::Close => {
            seg(6.0, 6.0, 18.0, 18.0);
            seg(18.0, 6.0, 6.0, 18.0);
        }
        Icon::Check => {
            line(&[(5.0, 12.5), (10.0, 17.2), (19.0, 7.0)]);
        }
        Icon::ArrowRight => {
            seg(4.0, 12.0, 20.0, 12.0);
            line(&[(14.0, 6.0), (20.0, 12.0), (14.0, 18.0)]);
        }
        Icon::ArrowLeft => {
            seg(20.0, 12.0, 4.0, 12.0);
            line(&[(10.0, 6.0), (4.0, 12.0), (10.0, 18.0)]);
        }
        Icon::ArrowUp => {
            seg(12.0, 20.0, 12.0, 4.5);
            line(&[(6.0, 10.0), (12.0, 4.0), (18.0, 10.0)]);
        }
        Icon::ArrowDown => {
            seg(12.0, 4.0, 12.0, 19.5);
            line(&[(6.0, 14.0), (12.0, 20.0), (18.0, 14.0)]);
        }
        Icon::ChevronDown => {
            line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]);
        }
        Icon::ChevronRight => {
            line(&[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]);
        }
        Icon::Folder => {
            line(&[
                (3.5, 7.0),
                (9.0, 7.0),
                (11.0, 9.2),
                (20.5, 9.2),
                (20.5, 19.0),
                (3.5, 19.0),
                (3.5, 7.0),
            ]);
        }
        Icon::File => {
            line(&[
                (6.0, 3.5),
                (14.0, 3.5),
                (18.5, 8.0),
                (18.5, 20.5),
                (6.0, 20.5),
                (6.0, 3.5),
            ]);
            line(&[(14.0, 3.5), (14.0, 8.2), (18.5, 8.2)]);
        }
        Icon::Play => {
            poly(&[(8.0, 4.8), (19.0, 12.0), (8.0, 19.2)], color);
        }
        Icon::Fullscreen => {
            line(&[(4.0, 9.0), (4.0, 4.0), (9.0, 4.0)]);
            line(&[(15.0, 4.0), (20.0, 4.0), (20.0, 9.0)]);
            line(&[(20.0, 15.0), (20.0, 20.0), (15.0, 20.0)]);
            line(&[(9.0, 20.0), (4.0, 20.0), (4.0, 15.0)]);
        }
        Icon::Collapse => {
            line(&[(9.0, 4.0), (9.0, 9.0), (4.0, 9.0)]);
            line(&[(15.0, 4.0), (15.0, 9.0), (20.0, 9.0)]);
            line(&[(20.0, 15.0), (15.0, 15.0), (15.0, 20.0)]);
            line(&[(4.0, 15.0), (9.0, 15.0), (9.0, 20.0)]);
        }
        Icon::Stop => {
            let r = Rect::from_min_max(p(6.0, 6.0), p(18.0, 18.0));
            painter.rect_filled(r, 2.0 * s, color);
        }
        Icon::Minus => {
            seg(5.0, 12.0, 19.0, 12.0);
        }
        Icon::Square => {
            painter.rect_stroke(
                Rect::from_min_max(p(5.5, 5.5), p(18.5, 18.5)),
                2.0 * s,
                stroke,
                eframe::egui::StrokeKind::Middle,
            );
        }
        Icon::Restore => {
            painter.rect_stroke(
                Rect::from_min_max(p(4.5, 8.0), p(16.0, 19.5)),
                2.0 * s,
                stroke,
                eframe::egui::StrokeKind::Middle,
            );
            line(&[(8.0, 5.5), (19.0, 5.5), (19.0, 15.5)]);
        }
        Icon::Laptop => {
            painter.rect_stroke(
                Rect::from_min_max(p(5.0, 5.0), p(19.0, 15.5)),
                2.2 * s,
                stroke,
                eframe::egui::StrokeKind::Middle,
            );
            line(&[(2.5, 18.6), (21.5, 18.6)]);
            seg(9.5, 18.6, 10.5, 17.4);
            seg(14.5, 18.6, 13.5, 17.4);
        }
        Icon::Windows => {
            let a = 6.2 * s;
            let gap = 1.8 * s;
            let b = 6.2 * s;
            for (x, y) in [(3.6, 3.6), (12.2, 3.6), (3.6, 12.2), (12.2, 12.2)] {
                painter.rect_filled(
                    Rect::from_min_size(p(x, y), vec2(a + (gap * 0.0), b)),
                    1.2 * s,
                    color,
                );
            }
        }
        Icon::Copy => {
            painter.rect_stroke(
                Rect::from_min_max(p(8.0, 8.0), p(20.0, 20.0)),
                2.4 * s,
                stroke,
                eframe::egui::StrokeKind::Middle,
            );
            line(&[(16.0, 8.0), (16.0, 4.0), (4.0, 4.0), (4.0, 16.0), (8.0, 16.0)]);
        }
        Icon::Eye => {
            line(&[(2.5, 12.0), (6.5, 7.2), (12.0, 5.5), (17.5, 7.2), (21.5, 12.0)]);
            line(&[(21.5, 12.0), (17.5, 16.8), (12.0, 18.5), (6.5, 16.8), (2.5, 12.0)]);
            circle(12.0, 12.0, 3.0, false);
        }
        Icon::Lock => {
            painter.rect_stroke(
                Rect::from_min_max(p(5.0, 10.5), p(19.0, 20.0)),
                2.6 * s,
                stroke,
                eframe::egui::StrokeKind::Middle,
            );
            line(&[(8.0, 10.5), (8.0, 7.5)]);
            line(&[(16.0, 10.5), (16.0, 7.5)]);
            let c = 4.8;
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = std::f32::consts::PI + (std::f32::consts::PI * i as f32 / 8.0);
                    p(12.0 + c * a.cos(), 7.3 + c * a.sin())
                })
                .collect();
            painter.add(Shape::line(pts, stroke));
            circle(12.0, 14.8, 1.3, true);
            seg(12.0, 15.6, 12.0, 17.4);
        }
        Icon::Info => {
            circle(12.0, 12.0, 8.8, false);
            circle(12.0, 7.9, 1.1, true);
            seg(12.0, 11.0, 12.0, 16.4);
        }
        Icon::Warning => {
            line(&[(12.0, 3.5), (22.0, 20.0), (2.0, 20.0), (12.0, 3.5)]);
            seg(12.0, 9.0, 12.0, 14.2);
            circle(12.0, 17.0, 1.0, true);
        }
    }
}

/// Draw an icon centered in a square of `size` at `center`.
pub fn paint_centered(
    painter: &Painter,
    icon: Icon,
    center: Pos2,
    size: f32,
    color: Color32,
    stroke_px: f32,
) {
    let rect = Rect::from_center_size(center, vec2(size, size));
    paint(painter, icon, rect, color, stroke_px);
}
