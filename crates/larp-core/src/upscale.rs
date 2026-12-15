//! Render size while DLSS, FSR, or DittoSR upscales, shared between the
//! upscaler runtime (`larp-gpu::dlss`) and the F10 settings menu (`larp-hle`)
//! so both always agree on grid rounding and the 256-tile lighting limit.

/// Both sides of the title's render size are multiples of 16 pixels.
pub const GRID: i32 = 16;

/// Maximum 16-pixel tiles per side that the title's tiled lighting can index
/// (tile coordinates are packed as `y << 8 | x` without masking `x`, so pixels
/// past `256 * 16 = 4096` wrap and remain unlit).
pub const MAX_TILES: i32 = 256;

/// Returns `scale`, clamped so neither render dimension exceeds `MAX_TILES * GRID`.
pub fn lit_scale(width: i32, height: i32, scale: f64) -> f64 {
    let longest = f64::from(width.max(height).max(1));
    scale.min(f64::from(MAX_TILES * GRID) / longest)
}

/// Scales `(width, height)` by `scale`, snapped to the nearest `GRID` multiple
/// that never exceeds the output dimension (minimum `GRID`).
pub fn scaled_size(width: i32, height: i32, scale: f64) -> (i32, i32) {
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

/// Render size for `(width, height)` at `scale`, honoring both [`lit_scale`]
/// and [`scaled_size`].
pub fn render_size(width: i32, height: i32, scale: f64) -> (i32, i32) {
    scaled_size(width, height, lit_scale(width, height, scale))
}

#[cfg(test)]
mod tests {
    use super::{GRID, MAX_TILES, lit_scale, render_size, scaled_size};

    #[test]
    fn render_size_stays_within_256_lighting_tiles() {
        assert_eq!(render_size(5120, 1440, 1.0), (4096, 1152));
        assert_eq!(render_size(5120, 2880, 1.0), (4096, 2304));
        assert_eq!(render_size(7680, 2160, 2.0 / 3.0), (4096, 1152));
        for (w, h) in [(5120, 1440), (5120, 2160), (5120, 2880), (7680, 2160), (2160, 5120)] {
            for s in [1.0, 0.95, 0.77, 0.58, 1.0 / 3.0] {
                let (rw, rh) = render_size(w, h, s);
                assert!((rw - 1) / GRID < MAX_TILES && (rh - 1) / GRID < MAX_TILES);
            }
        }
    }

    #[test]
    fn render_size_never_exceeds_output_and_keeps_normal_modes() {
        assert_eq!(scaled_size(1920, 1080, 1.0), (1920, 1072));
        assert_eq!(render_size(1920, 1080, 0.5), (960, 544));
        assert_eq!(render_size(3840, 2160, 1.0), (3840, 2160));
        assert_eq!(lit_scale(3840, 2160, 1.0), 1.0);
    }
}
