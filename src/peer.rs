//! Reaches a server at somebody's home without an opened port, in the way Syncthing does: by its public key.
//!
//! iroh finds the way: a direct connection through both routers if they allow it, otherwise an encrypted one over a
//! relay on the internet. Each TCP connection becomes one stream, so nothing else has to know about this.
// shortcut: uses n0's free relays, which limit the speed. Run an own iroh-relay if many friends cannot connect directly.
use iroh::{Endpoint, SecretKey, endpoint::presets, tls::CaTlsConfig};
use std::{error::Error, net::Ipv4Addr};
use tokio::{
    io::{copy_bidirectional, join},
    net::{TcpListener, TcpStream},
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

const PROTOCOL: &[u8] = b"voicespeak/1";

async fn endpoint(key: SecretKey) -> Result<Endpoint> {
    Ok(Endpoint::builder(presets::N0)
        .secret_key(key)
        .alpns(vec![PROTOCOL.to_vec()])
        .proxy_from_env()
        .ca_tls_config(CaTlsConfig::system())
        .bind()
        .await?)
}

/// Passes everything that arrives for `key` on to `port` on this computer.
pub async fn serve(key: [u8; 32], port: u16) -> Result<Endpoint> {
    let endpoint = endpoint(SecretKey::from_bytes(&key)).await?;
    let incoming = endpoint.clone();
    tokio::spawn(async move {
        while let Some(connection) = incoming.accept().await {
            tokio::spawn(async move {
                let Ok(connection) = connection.await else {
                    return;
                };
                while let Ok((send, recv)) = connection.accept_bi().await {
                    tokio::spawn(async move {
                        if let Ok(mut tcp) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
                            let _ = tcp.set_nodelay(true);
                            let _ = copy_bidirectional(&mut tcp, &mut join(recv, send)).await;
                        }
                    });
                }
            });
        }
    });
    Ok(endpoint)
}

/// Connects to the server with the public key `id`, and returns an address on this computer that leads there for as
/// long as the runtime lives.
pub async fn forward(id: &str) -> Result<String> {
    let endpoint = endpoint(SecretKey::generate()).await?;
    connect(endpoint, id.parse::<iroh::EndpointId>()?).await
}

async fn connect(endpoint: Endpoint, to: impl Into<iroh::EndpointAddr>) -> Result<String> {
    let connection = endpoint.connect(to, PROTOCOL).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = format!("ws://{}", listener.local_addr()?);
    tokio::spawn(async move {
        // Dropping the endpoint would close the connection.
        let _endpoint = endpoint;
        while let Ok((mut tcp, _)) = listener.accept().await {
            let connection = connection.clone();
            tokio::spawn(async move {
                let _ = tcp.set_nodelay(true);
                if let Ok((send, recv)) = connection.open_bi().await {
                    let _ = copy_bidirectional(&mut tcp, &mut join(recv, send)).await;
                }
            });
        }
    });
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn passes_both_ways_and_ends() {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = server.local_addr().unwrap().port();
        let host = serve([7; 32], port).await.unwrap();
        // The address is given, so this needs no internet.
        let guest = endpoint(SecretKey::generate()).await.unwrap();
        let address = connect(guest, host.addr()).await.unwrap();

        let mut client = TcpStream::connect(address.trim_start_matches("ws://"))
            .await
            .unwrap();
        client.write_all(b"question").await.unwrap();
        client.shutdown().await.unwrap();
        let (mut tcp, _) = server.accept().await.unwrap();
        let mut text = String::new();
        tcp.read_to_string(&mut text).await.unwrap();
        assert_eq!(text, "question");
        tcp.write_all(b"answer").await.unwrap();
        drop(tcp);
        text.clear();
        client.read_to_string(&mut text).await.unwrap();
        assert_eq!(text, "answer");
    }
}
