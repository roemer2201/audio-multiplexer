//! The application icon, drawn at runtime: one source feeding three outputs.
//! Used for the window and the notification area.

/// Edge length that suits the window, the taskbar and the notification area.
pub const SIZE: u32 = 64;

const BACKGROUND: [f32; 3] = [30.0, 94.0, 168.0];
const FOREGROUND: [f32; 3] = [255.0, 255.0, 255.0];

/// Positions and sizes in units of the edge length.
const SOURCE: (f32, f32) = (0.24, 0.5);
const OUTPUTS: [(f32, f32); 3] = [(0.76, 0.22), (0.76, 0.5), (0.76, 0.78)];
const SOURCE_RADIUS: f32 = 0.12;
const OUTPUT_RADIUS: f32 = 0.09;
const LINE_HALF_WIDTH: f32 = 0.03;
const CORNER_RADIUS: f32 = 0.2;

/// Returns the icon as `SIZE` x `SIZE` RGBA pixels with straight alpha.
pub fn rgba() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let point = (
                (x as f32 + 0.5) / SIZE as f32,
                (y as f32 + 0.5) / SIZE as f32,
            );
            let symbol = coverage(symbol_distance(point));
            for channel in 0..3 {
                let value =
                    BACKGROUND[channel] + (FOREGROUND[channel] - BACKGROUND[channel]) * symbol;
                pixels.push(value.round() as u8);
            }
            pixels.push((coverage(background_distance(point)) * 255.0).round() as u8);
        }
    }
    pixels
}

/// Antialiasing: turns a signed distance to an edge into pixel coverage.
fn coverage(distance: f32) -> f32 {
    (0.5 - distance * SIZE as f32).clamp(0.0, 1.0)
}

/// Signed distance to a square with rounded corners that fills the image.
fn background_distance((x, y): (f32, f32)) -> f32 {
    let inner = 0.5 - CORNER_RADIUS;
    let dx = (x - 0.5).abs() - inner;
    let dy = (y - 0.5).abs() - inner;
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - CORNER_RADIUS
}

fn symbol_distance(point: (f32, f32)) -> f32 {
    let source = line_distance(point, SOURCE, SOURCE) - SOURCE_RADIUS;
    OUTPUTS.iter().fold(source, |nearest, &output| {
        nearest
            .min(line_distance(point, output, output) - OUTPUT_RADIUS)
            .min(line_distance(point, SOURCE, output) - LINE_HALF_WIDTH)
    })
}

/// Distance to the line segment a-b, or to the point a if both are equal.
fn line_distance(point: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (px, py) = (point.0 - a.0, point.1 - a.1);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        ((px * dx + py * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - t * dx).hypot(py - t * dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_transparent_corners_and_a_visible_symbol() {
        let pixels = rgba();
        assert_eq!(pixels.len(), (SIZE * SIZE * 4) as usize);
        let at = |x: f32, y: f32| {
            let index = (y * SIZE as f32) as usize * SIZE as usize + (x * SIZE as f32) as usize;
            &pixels[index * 4..index * 4 + 4]
        };
        assert_eq!(at(0.0, 0.0)[3], 0);
        assert_eq!(at(0.5, 0.05), [30, 94, 168, 255]);
        for (x, y) in OUTPUTS.into_iter().chain([SOURCE]) {
            assert_eq!(at(x, y), [255, 255, 255, 255]);
        }
    }
}
