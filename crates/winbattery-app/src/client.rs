use std::io::{Read, Write};

use winbattery_core::ipc::{PIPE_NAME, Request, Response};

/// Test seam: BG_PIPE names a pipe that is not there, so the offline screen can
/// be captured without stopping the service on the owner's machine.
fn pipe_path() -> String {
    std::env::var("BG_PIPE").unwrap_or_else(|_| PIPE_NAME.to_string())
}

/// Blocking one-shot request to the service.
///
/// The service handles one request per pipe connection. The UI calls this from
/// the GPUI background executor so the render thread never waits on the pipe.
pub fn request(request: &Request) -> Result<Response, String> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_path())
        .map_err(|error| format!("The service did not answer ({error})"))?;

    let body = serde_json::to_vec(request).map_err(|error| error.to_string())?;
    pipe.write_all(&(body.len() as u32).to_le_bytes())
        .map_err(|error| error.to_string())?;
    pipe.write_all(&body).map_err(|error| error.to_string())?;
    pipe.flush().map_err(|error| error.to_string())?;

    let mut length = [0u8; 4];
    pipe.read_exact(&mut length)
        .map_err(|error| error.to_string())?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > 1024 * 1024 {
        return Err("invalid response from the service".to_string());
    }

    let mut response = vec![0u8; length];
    pipe.read_exact(&mut response)
        .map_err(|error| error.to_string())?;
    serde_json::from_slice(&response).map_err(|error| error.to_string())
}
