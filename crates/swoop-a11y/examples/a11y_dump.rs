//! Print the active window's elements as Swoop reads them, with timings.
//! `cargo run --release -p swoop-a11y --example a11y_dump [N]` (N snapshots).
use std::time::Instant;

#[tokio::main]
async fn main() -> Result<(), String> {
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(1);
    let t = Instant::now();
    let a11y = swoop_a11y::connect(true).await?;
    println!("connect_ms {:.1}", t.elapsed().as_secs_f64() * 1000.0);
    for i in 0..n {
        let t = Instant::now();
        let elements = a11y.snapshot().await?;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if i + 1 == n {
            for e in &elements {
                println!(
                    "element {:?} {:?} {} {} {} {}{}{}",
                    e.role,
                    e.name,
                    e.rect.x,
                    e.rect.y,
                    e.rect.width,
                    e.rect.height,
                    if e.focused { " focused" } else { "" },
                    if e.password { " password" } else { "" }
                );
            }
        }
        println!("snapshot_ms {ms:.1} elements {}", elements.len());
    }
    let t = Instant::now();
    let f = a11y.focused().await;
    println!(
        "focused_ms {:.1} {:?}",
        t.elapsed().as_secs_f64() * 1000.0,
        f.map(|e| (e.role, e.name, e.password))
    );
    Ok(())
}
