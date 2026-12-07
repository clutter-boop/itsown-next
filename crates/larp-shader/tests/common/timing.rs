use std::time::Duration;

pub fn percentiles(samples: &mut [Duration]) -> [Duration; 3] {
    samples.sort_unstable();
    [50, 95, 100].map(|p| samples[(samples.len() * p).div_ceil(100) - 1])
}
