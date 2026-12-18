//! Type text into the focused window with Swoop's own executor, as the agent
//! would. Used by bench/typing_apps.sh to check typing in real apps.
//!
//!     cargo run --release -p swoop-input --example type_text -- "Hola, ¿qué tal?"
//!
//! Prints how long the executor took, in milliseconds.

use std::time::Instant;

use swoop_core::{Action, Control, Executor};
use swoop_input::{EnigoExecutor, InputConfig};

fn main() {
    let text = std::env::args().nth(1).expect("usage: type_text <text>");
    let exec = EnigoExecutor::new(
        InputConfig {
            mouse_speed: 0.0,
            ..Default::default()
        },
        Control::new(),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let t = Instant::now();
    rt.block_on(exec.execute(&Action::TypeText {
        text,
        sensitive: false,
        paced: false,
    }))
    .expect("typing failed");
    println!("{:.1}", t.elapsed().as_secs_f64() * 1000.0);
}
