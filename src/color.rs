//! The single color type used throughout the engine: [`Color`].

use serde::{Deserialize, Serialize};

/// RGBA color (each channel 0.0–1.0), **sRGB-encoded as authored**.
///
/// The channel values mean what a paint program's color picker means: `0.5` gray is the
/// `#808080` a screenshot of it reads back, on text, sprites, UI rects, particles, lights and
/// the clear color alike (v0.166.0 — before that, sprites treated the same number as linear
/// and drew `0.5` as 188 while text drew it as 128). Alpha is plain coverage, not encoded.
///
/// The renderer converts to linear at the GPU boundary with [`Color::to_linear_array`] /
/// [`Color::to_linear_rgb`]; text goes to glyphon as [`Color::to_u8`] and glyphon does the
/// same conversion itself. For a value that is already linear — a physical quantity, or an
/// HDR intensity above 1.0 — build it with [`Color::linear`], which encodes it so the round
/// trip gives the value back exactly.
///
/// `From` conversions are provided for `[f32; 4]`, `[f32; 3]` (alpha 1.0) and `[u8; 4]`;
/// they all take sRGB-encoded values, like [`Color::rgba`].
///
/// ```
/// use engine::Color;
/// let red = Color::rgb(1.0, 0.0, 0.0);
/// assert_eq!(red, Color::hex(0xFF0000));
/// assert_eq!(red.to_array(), [1.0, 0.0, 0.0, 1.0]);
/// let from_arr: Color = [0.2, 0.4, 0.6, 1.0].into();
/// assert_eq!(from_arr.r, 0.2);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const WHITE: Self = Self::rgb(1.0, 1.0, 1.0);
    pub const BLACK: Self = Self::rgb(0.0, 0.0, 0.0);
    pub const TRANSPARENT: Self = Self::rgba(0.0, 0.0, 0.0, 0.0);
    pub const RED: Self = Self::rgb(1.0, 0.0, 0.0);
    pub const GREEN: Self = Self::rgb(0.0, 1.0, 0.0);
    pub const BLUE: Self = Self::rgb(0.0, 0.0, 1.0);

    /// Opaque color (alpha 1.0).
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    /// Color including alpha.
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Constructs from 0–255 integer channels.
    pub fn rgba_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    /// `0xRRGGBB` hex color (alpha 1.0).
    pub fn hex(rgb: u32) -> Self {
        Self::rgba_u8(
            ((rgb >> 16) & 0xff) as u8,
            ((rgb >> 8) & 0xff) as u8,
            (rgb & 0xff) as u8,
            255,
        )
    }

    /// Color from **linear** channels (alpha as-is), e.g. an HDR intensity above 1.0 or a
    /// physical light value. Stored sRGB-encoded like every other `Color`, so
    /// [`Color::to_linear_array`] returns these numbers again (within float rounding).
    ///
    /// ```
    /// use engine::Color;
    /// let hdr = Color::linear(2.0, 0.5, 0.0, 1.0);
    /// let back = hdr.to_linear_array();
    /// assert!((back[0] - 2.0).abs() < 1e-5 && (back[1] - 0.5).abs() < 1e-5);
    /// ```
    pub fn linear(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: linear_to_srgb(r),
            g: linear_to_srgb(g),
            b: linear_to_srgb(b),
            a,
        }
    }

    /// The stored (sRGB-encoded) channels as `[r, g, b, a]` — the numbers you authored.
    /// GPU code that treats the color as linear wants [`Color::to_linear_array`] instead.
    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// `[u8; 4]` for 8-bit channel uses such as text rendering.
    pub fn to_u8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }

    /// The stored (sRGB-encoded) channels without alpha. GPU code wants
    /// [`Color::to_linear_rgb`].
    pub fn to_rgb(self) -> [f32; 3] {
        [self.r, self.g, self.b]
    }

    /// `[r, g, b, a]` with rgb converted to linear and alpha unchanged — what a shader that
    /// multiplies or blends in linear space (every engine shader writing an sRGB target)
    /// needs.
    ///
    /// ```
    /// use engine::Color;
    /// let gray = Color::rgb(0.5, 0.5, 0.5).to_linear_array();
    /// assert!((gray[0] - 0.2140).abs() < 1e-3);
    /// assert_eq!(gray[3], 1.0);
    /// ```
    pub fn to_linear_array(self) -> [f32; 4] {
        [
            srgb_to_linear(self.r),
            srgb_to_linear(self.g),
            srgb_to_linear(self.b),
            self.a,
        ]
    }

    /// Linear rgb without alpha, e.g. for light colors.
    pub fn to_linear_rgb(self) -> [f32; 3] {
        [
            srgb_to_linear(self.r),
            srgb_to_linear(self.g),
            srgb_to_linear(self.b),
        ]
    }
}

/// sRGB-encoded channel → linear (IEC 61966-2-1 transfer function).
///
/// Extended beyond `0..=1` so HDR values survive: the upper branch continues past 1.0 and a
/// negative input is mirrored, so `srgb_to_linear(linear_to_srgb(x)) == x` for any finite `x`.
pub fn srgb_to_linear(c: f32) -> f32 {
    let a = c.abs();
    let l = if a <= 0.04045 {
        a / 12.92
    } else {
        ((a + 0.055) / 1.055).powf(2.4)
    };
    l.copysign(c)
}

/// Linear channel → sRGB-encoded, the inverse of [`srgb_to_linear`] (same extended range).
///
/// Use it to keep an old pre-v0.166.0 tint looking the same: `Color::rgb(v, v, v)` written
/// when sprites read channels as linear becomes `Color::rgb(linear_to_srgb(v), …)`
/// (`0.5` → `0.735`).
pub fn linear_to_srgb(c: f32) -> f32 {
    let a = c.abs();
    let s = if a <= 0.003_130_8 {
        a * 12.92
    } else {
        1.055 * a.powf(1.0 / 2.4) - 0.055
    };
    s.copysign(c)
}

impl Default for Color {
    fn default() -> Self {
        Self::WHITE
    }
}

impl From<[f32; 4]> for Color {
    fn from(c: [f32; 4]) -> Self {
        Self {
            r: c[0],
            g: c[1],
            b: c[2],
            a: c[3],
        }
    }
}

impl From<[f32; 3]> for Color {
    fn from(c: [f32; 3]) -> Self {
        Self::rgb(c[0], c[1], c[2])
    }
}

impl From<[u8; 4]> for Color {
    fn from(c: [u8; 4]) -> Self {
        Self::rgba_u8(c[0], c[1], c[2], c[3])
    }
}

impl From<Color> for [f32; 4] {
    fn from(c: Color) -> Self {
        c.to_array()
    }
}

impl From<Color> for [u8; 4] {
    fn from(c: Color) -> Self {
        c.to_u8()
    }
}

impl From<Color> for [f32; 3] {
    fn from(c: Color) -> Self {
        c.to_rgb()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_sets_opaque_alpha() {
        assert_eq!(Color::rgb(0.1, 0.2, 0.3).a, 1.0);
    }

    #[test]
    fn array_roundtrip() {
        let c = Color::rgba(0.25, 0.5, 0.75, 0.5);
        assert_eq!(c.to_array(), [0.25, 0.5, 0.75, 0.5]);
        assert_eq!(Color::from([0.25, 0.5, 0.75, 0.5]), c);
    }

    #[test]
    fn u8_and_hex() {
        assert_eq!(Color::rgba_u8(255, 0, 0, 255), Color::RED);
        assert_eq!(Color::hex(0xFF0000), Color::RED);
        assert_eq!(Color::WHITE.to_u8(), [255, 255, 255, 255]);
        assert_eq!(Color::from([0u8, 255, 0, 255]), Color::GREEN);
    }

    #[test]
    fn srgb_linear_known_values() {
        assert_eq!(srgb_to_linear(0.0), 0.0);
        assert!((srgb_to_linear(1.0) - 1.0).abs() < 1e-6);
        assert!((srgb_to_linear(0.5) - 0.214_041).abs() < 1e-5);
        // The v0.166.0 migration figure quoted in the CHANGELOG.
        assert!((linear_to_srgb(0.5) - 0.735_357).abs() < 1e-5);
        // 128/255 round-trips to 128 through the 8-bit path, the property the text/sprite
        // render test leans on.
        let l = srgb_to_linear(128.0 / 255.0);
        assert_eq!((linear_to_srgb(l) * 255.0).round(), 128.0);
    }

    #[test]
    fn srgb_linear_roundtrip_including_hdr_and_negative() {
        for &x in &[
            0.0, 0.001, 0.003, 0.04, 0.2, 0.5, 0.9, 1.0, 1.5, 4.0, 16.0, -0.3,
        ] {
            let back = srgb_to_linear(linear_to_srgb(x));
            assert!((back - x).abs() <= 1e-5 * x.abs().max(1.0), "{x} -> {back}");
        }
    }

    #[test]
    fn linear_ctor_and_accessors() {
        let c = Color::linear(0.214_041, 2.0, 0.0, 0.25);
        assert!((c.r - 0.5).abs() < 1e-5, "stored encoded: {}", c.r);
        assert_eq!(c.a, 0.25, "alpha is never encoded");
        let l = c.to_linear_array();
        assert!((l[1] - 2.0).abs() < 1e-5);
        assert_eq!(l[3], 0.25);
        assert_eq!(Color::WHITE.to_linear_array(), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(Color::BLACK.to_linear_rgb(), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn rgb3_fills_alpha() {
        let c: Color = [0.4, 0.5, 0.6].into();
        assert_eq!(c.a, 1.0);
        assert_eq!(c.to_rgb(), [0.4, 0.5, 0.6]);
    }
}
