//! Prints logs sent with "Send log": `cargo run -p colormetr-core --example fetch_log`
//! The log code is read from standard input, so it stays out of shell history.

use colormetr_core::relay::{LogCode, fetch};

fn main() -> Result<(), String> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    let code = LogCode::parse(&line).ok_or("That is not a log code.")?;
    let logs = fetch(&code)?;
    if logs.is_empty() {
        println!("No logs yet. New ones can take a few seconds to appear, and all are deleted after about 12 hours.");
    }
    for l in logs {
        println!("{l}");
    }
    Ok(())
}
