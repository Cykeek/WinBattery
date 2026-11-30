use std::io;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;
use winbattery_core::ipc::{PIPE_NAME, Request, Response};

pub async fn request(request: &Request) -> io::Result<Response> {
    let mut pipe = ClientOptions::new().open(PIPE_NAME)?;
    let bytes = serde_json::to_vec(request)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    pipe.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    pipe.write_all(&bytes).await?;
    pipe.flush().await?;

    let mut length = [0u8; 4];
    pipe.read_exact(&mut length).await?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid response frame",
        ));
    }
    let mut body = vec![0u8; length];
    pipe.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}
