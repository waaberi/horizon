//! Profile the two mandatory passes over gameplay-facts.json independently.
//! Build with `cargo build --release -p horizon-client-lib --example gameplay_decode_profile`.
//! Each invocation runs one phase in a separate process for CPU/RSS measurements.
use horizon_world::gameplay_facts;
use std::{hint::black_box, path::Path, time::Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = args.next().ok_or("expected resource directory")?;
    let mode = args.next().ok_or("expected validate or typed")?;
    if mode != "validate" && mode != "typed" {
        return Err("expected validate or typed".into());
    }
    let total = Instant::now();
    let path = Path::new(&root).join("gameplay-facts.json");
    let bytes = std::fs::read(&path)?;
    let started = Instant::now();
    if mode == "validate" {
        gameplay_facts::validate(&path, &bytes)?;
    } else {
        black_box(gameplay_facts::project(&path, &bytes)?);
    }
    println!("phase_ms={:.3}", started.elapsed().as_secs_f64() * 1000.0);
    println!("total_ms={:.3}", total.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}
