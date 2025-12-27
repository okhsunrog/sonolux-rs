pub fn hamming(n: usize) -> Vec<f32> {
    // numpy.hamming equivalent
    // Handle edge cases explicitly to avoid divide-by-zero when n <= 1.
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![1.0];
    }
    let mut w = Vec::with_capacity(n);
    for i in 0..n {
        let v = 0.54 - 0.46 * (2.0 * std::f32::consts::PI * i as f32 / (n as f32 - 1.0)).cos();
        w.push(v);
    }
    w
}
