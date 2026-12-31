//! A pretend Apple TV, on this computer only.
//!
//!     cargo run -p tv --example pretend_tv -- PORT
//!
//! Its code is 2580. It takes one word per line: `sleep`, `saver`, `wake`, `idle`, the same with `quietly` before it when
//! it shouldn't tell anybody, `cut`, `freeze`, `fine` and `forget`. It ends with its input.

use std::io::{BufRead, stdin};

use tokio::{sync::mpsc, task::spawn_blocking};
use tv::pretend::{Attention, PretendTv, Trouble};

const CODE: &str = "2580";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::args().nth(1).ok_or("which port?")?.parse()?;
    let tv = PretendTv::start(port, CODE).await?;
    println!("the pretend TV is awake, and its code is {CODE}");
    let (sender, mut lines) = mpsc::channel(1);
    spawn_blocking(move || {
        for line in stdin().lock().lines().map_while(Result::ok) {
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    while let Some(line) = lines.recv().await {
        let (tells, word) = match line.trim().strip_prefix("quietly ") {
            Some(word) => (false, word),
            None => (true, line.trim()),
        };
        match word {
            "sleep" => tv.set(Attention::Asleep, tells),
            "saver" => tv.set(Attention::ScreenSaver, tells),
            "wake" => tv.set(Attention::Awake, tells),
            "idle" => tv.set(Attention::Idle, tells),
            "cut" => tv.trouble(Trouble::CutOff),
            "freeze" => tv.trouble(Trouble::Frozen),
            "fine" => tv.trouble(Trouble::None),
            "forget" => tv.forget(),
            _ => {
                println!("what is `{word}`?");
                continue;
            }
        }
        println!("{word}");
    }
    Ok(())
}
