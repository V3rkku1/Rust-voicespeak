# Voicespeak

Self-hosted group chat in Rust: text messages, voice and screen share, used from the browser.

    PASSWORD=choose-a-long-one cargo run --release

Open http://127.0.0.1:3000. Set `ADDR` (for example `0.0.0.0:3000`) to listen elsewhere.

Browsers allow microphone and screen capture only on `localhost` or HTTPS. To let others join,
put an HTTPS reverse proxy that keeps the `Host` header in front, for example
`caddy reverse-proxy --from chat.example.com --to 127.0.0.1:3000`.

## Limits

- Message history is the last 200 per room, in memory. A restart clears it.
- Voice and screens go directly between browsers, so people in voice can see each other's IP address.
  Comfortable up to about 6 people per room.
- No TURN server: people behind strict NATs may not connect to each other.
- Rooms are the `ROOMS` list in `src/main.rs` and the matching buttons in `src/index.html`.
