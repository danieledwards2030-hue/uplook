//! Run on a computer with a screen: signs in to Starlink and saves the login locked
//! to a server's public key.

use dishy_cloud::signin;
use std::path::Path;

const FILE: &str = "starlink-login.age";

fn run() -> Result<(), String> {
    let key = std::env::args()
        .nth(1)
        .ok_or("Usage: starlink-login <the age1... key that `starlink-mcp setup` printed>")?;
    let key: dishy_mcp::PublicKey = key
        .trim()
        .parse()
        .map_err(|_| "That is not a public key. It should start with age1.")?;
    println!("Sign in to Starlink in the window that opens. It closes by itself.");
    let session = signin::run()?.ok_or("The sign-in window was closed.")?;
    if !session.is_signed_in() {
        return Err("That sign-in did not finish.".into());
    }
    std::fs::write(Path::new(FILE), dishy_mcp::seal(&session, &key)?).map_err(|e| e.to_string())?;
    println!("Saved {FILE}. Only your server can open it. Copy it there, then on the server run:");
    println!("  starlink-mcp add-login {FILE}");
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
