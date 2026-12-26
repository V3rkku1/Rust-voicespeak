//! The server without the app, for a machine without a screen.
use axum::serve::ListenerExt;
use std::{env, path::PathBuf};
use voicespeak::server::{open, reset_password};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(env::var("DATA").unwrap_or("data".into()));
    match &env::args().skip(1).collect::<Vec<_>>()[..] {
        [] => {}
        [command, name] if command == "reset-password" => {
            println!("New password for {name}: {}", reset_password(&dir, name)?);
            return Ok(());
        }
        _ => return Err("usage: voicespeak-server [reset-password NAME]".into()),
    }

    let addr = env::var("ADDR").unwrap_or("127.0.0.1:3000".into());
    let opened = open(&dir, env::var("INVITE").ok())?;
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("Voicespeak server on {addr}, data in {}", dir.display());
    println!("Invite code: {}", opened.invite);
    // Nagle's algorithm would hold back small voice packets.
    let listener = listener.tap_io(|tcp| drop(tcp.set_nodelay(true)));
    axum::serve(listener, opened.router).await?;
    Ok(())
}
