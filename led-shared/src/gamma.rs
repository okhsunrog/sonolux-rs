/// Gamma correction lookup table for LED brightness correction.
///
/// LEDs have a non-linear relationship between PWM duty cycle and perceived brightness.
/// Gamma correction compensates for this by applying a power curve to the input values.
///
/// The standard formula is: output = 255 * (input / 255)^gamma
/// We use gamma = 2.0 for simplicity and good perceptual results.
pub const GAMMA_TABLE: [u8; 256] = generate_gamma_table();

/// Generates a gamma correction lookup table at compile time.
///
/// Formula: output = 255 * (input / 255)^2.0
const fn generate_gamma_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        // Use integer arithmetic to avoid floating point in const fn
        // (input / 255)^2 = (input * input) / (255 * 255)
        let squared = (i * i) as u32;
        let corrected = (squared * 255 + 32512) / 65025; // +32512 for rounding (255*255/2)
        table[i] = corrected as u8;
        i += 1;
    }
    table
}

/// Applies gamma correction to a single RGB pixel.
///
/// # Arguments
/// * `rgb` - Input RGB pixel [r, g, b] with values 0-255
///
/// # Returns
/// Gamma-corrected RGB pixel [r', g', b']
#[inline]
pub fn apply_gamma(rgb: [u8; 3]) -> [u8; 3] {
    [
        GAMMA_TABLE[rgb[0] as usize],
        GAMMA_TABLE[rgb[1] as usize],
        GAMMA_TABLE[rgb[2] as usize],
    ]
}

/// Applies gamma correction to individual color component
#[inline]
pub fn apply_gamma_u8(value: u8) -> u8 {
    GAMMA_TABLE[value as usize]
}

/// Applies gamma correction to a slice of RGB pixels in place.
///
/// # Arguments
/// * `pixels` - Mutable slice of RGB pixels to correct
pub fn apply_gamma_to_slice(pixels: &mut [[u8; 3]]) {
    for pixel in pixels.iter_mut() {
        *pixel = apply_gamma(*pixel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gamma_table_endpoints() {
        assert_eq!(GAMMA_TABLE[0], 0);
        assert_eq!(GAMMA_TABLE[255], 255);
    }

    #[test]
    fn test_gamma_table_known_values() {
        // Test against known values
        assert_eq!(GAMMA_TABLE[16], 1);
        assert_eq!(GAMMA_TABLE[32], 4);
        assert_eq!(GAMMA_TABLE[64], 16);
        assert_eq!(GAMMA_TABLE[128], 64);
        assert_eq!(GAMMA_TABLE[192], 145);
    }

    #[test]
    fn test_apply_gamma() {
        let input = [128, 64, 192];
        let output = apply_gamma(input);
        assert_eq!(output, [64, 16, 145]);
    }
}
