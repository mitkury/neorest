//! Optional HTTP/3 listener. The authenticated HTTP bootstrap supplies a single-use ticket.
use crate::session::Lease;
use crate::{Envelope, Error, Result, Server};
use std::collections::HashMap;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    task::JoinSet,
};
use wtransport::{Endpoint, endpoint::endpoint_side::Server as EndpointServer};

impl Server {
    /// The caller configures TLS and UDP binding through wtransport, without a provider abstraction.
    /// Runs until shutdown or cancellation. Dropping this future closes its endpoint and child tasks.
    pub async fn serve_webtransport(&self, endpoint: Endpoint<EndpointServer>) {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                _ = self.0.shutdown.cancelled() => break,
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
                incoming = endpoint.accept() => {
                    // Also bound handshakes which have not presented their ticket yet.
                    if tasks.len() >= self.config().max_connections { drop(incoming); continue; }
                    let server = self.clone();
                    tasks.spawn(async move {
                        let Ok(Ok(request)) = tokio::time::timeout(server.config().request_timeout, incoming).await else { return };
                        let Ok(url) = url::Url::parse(&format!("https://localhost{}", request.path())) else { request.forbidden().await; return };
                        if url.path() != "/.neorest" { request.not_found().await; return; }
                        let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
                        let connection = match (query.get("secret"), query.get("clientId"), query.get("upgradeToken")) {
                            (Some(secret), Some(client), Some(token)) => server.upgrade(secret, client, token),
                            _ => Err(Error::new(401, "Missing ticket")),
                        };
                        let Ok((connection, generation)) = connection else { request.forbidden().await; return; };
                        let lease = Lease(connection, generation);
                        let Ok(Ok(transport)) = tokio::time::timeout(server.config().request_timeout, request.accept()).await else { return };
                        let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(server.config().request_timeout, transport.accept_bi()).await else {
                            transport.close(0u32.into(), b"Stream timeout"); return;
                        };
                        let reader = async {
                            loop {
                                let envelope = tokio::time::timeout(server.config().idle_timeout, read_frame(&mut recv, server.config().max_message_bytes)).await
                                    .map_err(|_| Error::new(408, "Idle timeout"))??;
                                if let Some(text) = server.process(&lease.0, lease.1, envelope).await? { lease.0.enqueue(text)?; }
                            }
                            #[allow(unreachable_code)] Ok::<(), Error>(())
                        };
                        let writer = async {
                            loop {
                                let notified = lease.0.0.ready.notified();
                                tokio::pin!(notified); notified.as_mut().enable();
                                while let Some(text) = lease.0.take(lease.1) {
                                    tokio::time::timeout(server.config().request_timeout, write_frame(&mut send, text.as_bytes(), server.config().max_message_bytes)).await
                                        .map_err(|_| Error::new(408, "Write timeout"))??;
                                }
                                notified.await;
                            }
                            #[allow(unreachable_code)] Ok::<(), Error>(())
                        };
                        tokio::select! {
                            _ = reader => {},
                            _ = writer => {},
                            _ = lease.0.closed() => {},
                            _ = transport.closed() => {},
                        }
                        transport.close(0u32.into(), b"Closed");
                    });
                }
            }
        }
        endpoint.close(0u32.into(), b"Server shutdown");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
}

/// Four-byte network-order length followed by one JSON envelope. Limits are checked before allocation.
pub async fn read_frame(reader: &mut (impl AsyncRead + Unpin), max: usize) -> Result<Envelope> {
    let size = reader.read_u32().await.map_err(io_error)? as usize;
    if size == 0 || size > max {
        return Err(Error::new(413, "Invalid frame size"));
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).await.map_err(io_error)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::bad_request("Invalid frame JSON"))
}
pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
    max: usize,
) -> Result<()> {
    if bytes.is_empty() || bytes.len() > max || bytes.len() > u32::MAX as usize {
        return Err(Error::new(413, "Invalid frame size"));
    }
    writer
        .write_u32(bytes.len() as u32)
        .await
        .map_err(io_error)?;
    writer.write_all(bytes).await.map_err(io_error)?;
    writer.flush().await.map_err(io_error)
}
fn io_error(_: std::io::Error) -> Error {
    Error::new(503, "WebTransport stream closed")
}

/// A native WebTransport client connection using a caller-configured, certificate-verifying endpoint.
/// Use the normal HTTP bootstrap to obtain the URL's ticket. Events and responses share this stream.
pub struct Client {
    connection: wtransport::Connection,
    send: wtransport::SendStream,
    recv: wtransport::RecvStream,
    max: usize,
}
impl Client {
    pub async fn connect(
        endpoint: &Endpoint<wtransport::endpoint::endpoint_side::Client>,
        url: &str,
        max: usize,
    ) -> Result<Self> {
        let connection = endpoint
            .connect(url)
            .await
            .map_err(|_| Error::new(503, "WebTransport connect failed"))?;
        let (send, recv) = connection
            .open_bi()
            .await
            .map_err(|_| Error::unavailable())?
            .await
            .map_err(|_| Error::unavailable())?;
        Ok(Self {
            connection,
            send,
            recv,
            max,
        })
    }
    pub async fn send(&mut self, envelope: &Envelope) -> Result<()> {
        write_frame(
            &mut self.send,
            &serde_json::to_vec(envelope).unwrap(),
            self.max,
        )
        .await
    }
    pub async fn recv(&mut self) -> Result<Envelope> {
        read_frame(&mut self.recv, self.max).await
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.connection.close(0u32.into(), b"Client closed");
    }
}
