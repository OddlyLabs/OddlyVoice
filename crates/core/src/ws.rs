use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Dropping the guard cancels the associated transport worker.
pub use tokio_util::task::AbortOnDropHandle as AbortOnDrop;
