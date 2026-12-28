use std::sync::OnceLock;
use tauri::image::Image;

pub const ID: &str = "meter";
pub const SAMPLES: usize = 28;

const SIZE: u32 = 64;
const FRAME_MIN: f32 = 1.5;
const FRAME_MAX: f32 = SIZE as f32 - 1.5;
const RADIUS: f32 = 7.0;
const PLOT_L: f32 = 8.0;
const PLOT_R: f32 = SIZE as f32 - 8.0;
const PLOT_T: f32 = 8.5;
const PLOT_B: f32 = SIZE as f32 - 8.5;

#[derive(Clone, Copy)]
struct PlotPoint {
    x: f32,
    y: f32,
    percent: f32,
}

pub fn color_for(percent: f64) -> (u8, u8, u8) {
    if percent < 50.0 {
        (34, 197, 94)
    } else if percent < 80.0 {
        (245, 158, 11)
    } else {
        (239, 68, 68)
    }
}

fn base_template() -> &'static Vec<u8> {
    static BASE: OnceLock<Vec<u8>> = OnceLock::new();
    BASE.get_or_init(|| {
        let size = SIZE as usize;
        let mut rgba = vec![0u8; size * size * 4];
        for y in 0..size {
            let fy = y as f32 + 0.5;
            for x in 0..size {
                let fx = x as f32 + 0.5;
                let sdf = rbox(fx, fy, FRAME_MIN, FRAME_MIN, FRAME_MAX, FRAME_MAX, RADIUS);
                let frame = cover(-sdf);
                if frame <= 0.0 {
                    continue;
                }
                blend(&mut rgba, x, y, (12, 13, 16), frame);

                let inner = cover(-rbox(
                    fx,
                    fy,
                    PLOT_L - 1.2,
                    PLOT_T - 1.2,
                    PLOT_R + 1.2,
                    PLOT_B + 1.2,
                    3.2,
                ));
                if inner > 0.0 {
                    blend(&mut rgba, x, y, (8, 9, 12), inner * frame);
                }

                let edge = (0.9 - sdf.abs()).clamp(0.0, 1.0);
                if edge > 0.0 {
                    blend(&mut rgba, x, y, (46, 48, 56), edge * 0.95);
                }
            }
        }
        rgba
    })
}

pub fn render_rgba(history: &[f64]) -> Vec<u8> {
    let size = SIZE as usize;
    let mut rgba = base_template().clone();
    let points = plot_points(history, PLOT_L, PLOT_R, PLOT_T, PLOT_B);
    if points.len() < 2 {
        return rgba;
    }

    let x_start = (PLOT_L - 0.5).ceil().max(0.0) as usize;
    let x_end = ((PLOT_R - 0.5).floor() as usize).min(size - 1);
    let y_start = (PLOT_T - 0.5).ceil().max(0.0) as usize;
    let y_end = ((PLOT_B).floor() as usize).min(size - 1);

    for x in x_start..=x_end {
        let fx = x as f32 + 0.5;
        if fx < PLOT_L || fx > PLOT_R {
            continue;
        }
        let Some((ly, percent)) = sample_at(&points, fx) else {
            continue;
        };
        let color = color_for(percent as f64);
        let first_y = ((ly - 1.4 - 0.5).floor().max(y_start as f32)) as usize;
        for y in first_y..=y_end {
            let fy = y as f32 + 0.5;
            if fy < PLOT_T || fy > PLOT_B + 0.5 {
                continue;
            }
            let cover_px = (fy - (ly - 0.9) + 0.5).clamp(0.0, 1.0);
            if cover_px > 0.0 {
                blend(&mut rgba, x, y, color, cover_px);
            }
        }
    }

    rgba
}

pub fn image_from_rgba(rgba: Vec<u8>) -> Image<'static> {
    Image::new_owned(rgba, SIZE, SIZE)
}

pub fn render(history: &[f64]) -> Image<'static> {
    image_from_rgba(render_rgba(history))
}

fn plot_points(history: &[f64], left: f32, right: f32, top: f32, bottom: f32) -> Vec<PlotPoint> {
    let n = history.len().min(SAMPLES);
    if n == 0 {
        return Vec::new();
    }
    let start = SAMPLES - n;
    let src = &history[history.len() - n..];
    let mut points: Vec<PlotPoint> = src
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let percent = (*v as f32).clamp(0.0, 100.0);
            let slot = start + i;
            PlotPoint {
                x: left + (right - left) * slot as f32 / (SAMPLES - 1) as f32,
                y: bottom - (bottom - top) * (percent / 100.0),
                percent,
            }
        })
        .collect();
    if points.len() == 1 {
        let slot_w = (right - left) / (SAMPLES - 1) as f32;
        let p = points[0];
        points.insert(
            0,
            PlotPoint {
                x: (p.x - slot_w).max(left),
                y: p.y,
                percent: p.percent,
            },
        );
    }
    points
}

fn sample_at(points: &[PlotPoint], x: f32) -> Option<(f32, f32)> {
    for pair in points.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if x + 0.001 < a.x || x - 0.001 > b.x {
            continue;
        }
        let span = b.x - a.x;
        let t = if span < 0.001 {
            0.0
        } else {
            ((x - a.x) / span).clamp(0.0, 1.0)
        };
        let y = a.y + (b.y - a.y) * t;
        let percent = a.percent + (b.percent - a.percent) * t;
        return Some((y, percent));
    }
    None
}

fn rbox(px: f32, py: f32, minx: f32, miny: f32, maxx: f32, maxy: f32, r: f32) -> f32 {
    let cx = (minx + maxx) * 0.5;
    let cy = (miny + maxy) * 0.5;
    let hw = (maxx - minx) * 0.5;
    let hh = (maxy - miny) * 0.5;
    let dx = (px - cx).abs() - (hw - r);
    let dy = (py - cy).abs() - (hh - r);
    dx.max(0.0).hypot(dy.max(0.0)) + dx.min(0.0).max(dy.min(0.0)) - r
}

fn cover(signed: f32) -> f32 {
    (0.55 + signed).clamp(0.0, 1.0)
}

fn blend(buf: &mut [u8], x: usize, y: usize, rgb: (u8, u8, u8), alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let i = (y * SIZE as usize + x) * 4;
    if i + 3 >= buf.len() {
        return;
    }
    let da = buf[i + 3] as f32 / 255.0;
    let out_a = a + da * (1.0 - a);
    if out_a <= 0.0 {
        return;
    }
    let over = |s: u8, d: u8| ((s as f32 * a + d as f32 * da * (1.0 - a)) / out_a).round() as u8;
    buf[i] = over(rgb.0, buf[i]);
    buf[i + 1] = over(rgb.1, buf[i + 1]);
    buf[i + 2] = over(rgb.2, buf[i + 2]);
    buf[i + 3] = (out_a * 255.0).round() as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_render(history: &[f64]) -> Vec<u8> {
        let size = SIZE as usize;
        let mut rgba = vec![0u8; size * size * 4];
        let points = plot_points(history, PLOT_L, PLOT_R, PLOT_T, PLOT_B);
        for y in 0..size {
            for x in 0..size {
                let fx = x as f32 + 0.5;
                let fy = y as f32 + 0.5;
                let frame = cover(-rbox(
                    fx, fy, FRAME_MIN, FRAME_MIN, FRAME_MAX, FRAME_MAX, RADIUS,
                ));
                if frame <= 0.0 {
                    continue;
                }
                blend(&mut rgba, x, y, (12, 13, 16), frame);
                let inner = cover(-rbox(
                    fx,
                    fy,
                    PLOT_L - 1.2,
                    PLOT_T - 1.2,
                    PLOT_R + 1.2,
                    PLOT_B + 1.2,
                    3.2,
                ));
                if inner > 0.0 {
                    blend(&mut rgba, x, y, (8, 9, 12), inner * frame);
                }
                let in_plot = (PLOT_L..=PLOT_R).contains(&fx) && (PLOT_T..=PLOT_B + 0.5).contains(&fy);
                if in_plot {
                    if let Some((ly, percent)) = sample_at(&points, fx) {
                        let cover_px = (fy - (ly - 0.9) + 0.5).clamp(0.0, 1.0);
                        if cover_px > 0.0 {
                            blend(&mut rgba, x, y, color_for(percent as f64), cover_px);
                        }
                    }
                }
                let sdf = rbox(fx, fy, FRAME_MIN, FRAME_MIN, FRAME_MAX, FRAME_MAX, RADIUS);
                let edge = (0.9 - sdf.abs()).clamp(0.0, 1.0);
                if edge > 0.0 {
                    blend(&mut rgba, x, y, (46, 48, 56), edge * 0.95);
                }
            }
        }
        rgba
    }

    #[test]
    fn optimized_render_matches_reference_byte_for_byte() {
        for sample in [
            vec![],
            vec![42.0],
            vec![10.0, 55.0, 85.0, 100.0, 0.0, 62.5],
        ] {
            assert_eq!(render_rgba(&sample), reference_render(&sample));
        }
    }
}
