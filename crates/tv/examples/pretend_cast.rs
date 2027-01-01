//! A pretend Google TV. Reads one state per line and ends at EOF.

use std::io::{BufRead, stdin};
use tv::cast::pretend::{PretendTv, State};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tv = PretendTv::start(0).await?;
    println!("{}", tv.port);
    tokio::task::spawn_blocking(move || {
        for line in stdin().lock().lines().map_while(Result::ok) {
            tv.set(match line.as_str() {
                "on" => State::On,
                "standby" => State::Standby,
                "missing" => State::Missing,
                "silent" => State::Silent,
                "cut" => State::Cut,
                _ => continue,
            });
        }
    })
    .await?;
    Ok(())
}
