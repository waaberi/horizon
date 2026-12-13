//! Send deterministic stereo frames through the WASI audio imports.
#[path = "../../web/browser/audio/output.rs"]
mod output;

fn main() {
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut block = [0.0; 512 * 2];
    for (i, stereo) in block.chunks_exact_mut(2).enumerate() {
        let value = (i + 1) as f32 / 1024.0;
        stereo.copy_from_slice(&[value, -value]);
    }
    for _ in 0..3 {
        assert!(output::write(&block, &stop));
    }
    println!("{}", output::sample_rate());
}
