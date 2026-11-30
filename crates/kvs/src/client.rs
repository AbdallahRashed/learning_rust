//! The async client: one TCP connection, one request in flight at a time.

use tokio::io::BufReader;
use tokio::net::{TcpStream, ToSocketAddrs};

use crate::protocol::{Request, Response, read_frame, write_frame};
use crate::{KvError, Result};

#[derive(Debug)]
pub struct KvClient {
    stream: BufReader<TcpStream>,
}

impl KvClient {
    pub async fn connect(addr: impl ToSocketAddrs) -> Result<Self> {
        let stream = TcpStream::connect(addr).await?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream: BufReader::new(stream),
        })
    }

    async fn call(&mut self, request: Request) -> Result<Response> {
        write_frame(self.stream.get_mut(), &request.encode()).await?;
        let payload = read_frame(&mut self.stream)
            .await?
            .ok_or_else(|| KvError::Protocol("server closed the connection".into()))?;
        match Response::decode(&payload).map_err(|e| KvError::Protocol(e.to_string()))? {
            Response::Error(msg) => Err(KvError::Server(msg)),
            response => Ok(response),
        }
    }

    pub async fn get(&mut self, key: impl Into<Vec<u8>>) -> Result<Option<Vec<u8>>> {
        match self.call(Request::Get { key: key.into() }).await? {
            Response::Value(v) => Ok(Some(v)),
            Response::None => Ok(None),
            other => Err(unexpected(other)),
        }
    }

    pub async fn set(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Result<()> {
        let request = Request::Set {
            key: key.into(),
            value: value.into(),
        };
        match self.call(request).await? {
            Response::Ok => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// Errors with [`KvError::KeyNotFound`], like [`KvStore::remove`](crate::KvStore::remove).
    pub async fn remove(&mut self, key: impl Into<Vec<u8>>) -> Result<()> {
        match self.call(Request::Remove { key: key.into() }).await? {
            Response::Ok => Ok(()),
            Response::NotFound => Err(KvError::KeyNotFound),
            other => Err(unexpected(other)),
        }
    }
}

fn unexpected(response: Response) -> KvError {
    KvError::Protocol(format!("unexpected response {response:?}"))
}
