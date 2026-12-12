use super::*;

#[test]
fn output_delay_counts_existing_pcm_and_the_midpoint() {
    assert_eq!(delay_ms(96_000, 1024 - 2048, 2, 48_000.0), 979);
    assert_eq!(delay_ms(0, -2048, 2, 48_000.0), 0);
}
