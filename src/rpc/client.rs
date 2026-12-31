use capnp_rpc::{RpcSystem, rpc_twoparty_capnp, twoparty};
use futures::AsyncReadExt;

use super::convert::{fill_frame_builder, frame_from_reader};
use super::endpoint::Endpoint;
use super::read_con_capnp::read_con_service;
use super::{set_compatibility_stamp, validate_compatibility_stamp};
use crate::error::{ConvertError, ParseError};
use crate::types::ConFrame;

/// A failure the server reported. Cap'n Proto carries only its text, so a
/// non-finite cell or atom value is rebuilt as the typed
/// [`ConvertError::Parse`]; any other failure stays the [`capnp::Error`].
fn remote_error(error: capnp::Error) -> Box<dyn std::error::Error> {
    let reason = error
        .extra
        .strip_prefix("remote exception: ")
        .unwrap_or(&error.extra);
    match ParseError::from_non_finite_text(reason) {
        Some(cell) => Box::new(ConvertError::Parse(cell)),
        None => Box::new(error),
    }
}

/// A synchronous RPC client that wraps the Cap'n Proto async transport.
pub struct RpcClient {
    endpoint: Endpoint,
    runtime: tokio::runtime::Runtime,
}

async fn connect_service(
    endpoint: &Endpoint,
) -> Result<read_con_service::Client, Box<dyn std::error::Error>> {
    match endpoint {
        Endpoint::Tcp(addr) => {
            let stream = tokio::net::TcpStream::connect(addr).await?;
            stream.set_nodelay(true)?;
            Ok(bootstrap_client(stream))
        }
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            let stream = tokio::net::UnixStream::connect(path).await?;
            Ok(bootstrap_client(stream))
        }
    }
}

fn bootstrap_client<S>(stream: S) -> read_con_service::Client
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + 'static,
{
    let (reader, writer) = tokio_util::compat::TokioAsyncReadCompatExt::compat(stream).split();
    let network = twoparty::VatNetwork::new(
        reader,
        writer,
        rpc_twoparty_capnp::Side::Client,
        Default::default(),
    );
    let mut rpc_system = RpcSystem::new(Box::new(network), None);
    let service: read_con_service::Client = rpc_system.bootstrap(rpc_twoparty_capnp::Side::Server);
    tokio::task::spawn_local(rpc_system);
    service
}

impl RpcClient {
    /// Creates a new RPC client targeting TCP `host:port` or Unix `unix:/path`.
    pub fn new(addr: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(Self {
            endpoint: Endpoint::parse(addr)?,
            runtime,
        })
    }

    /// Parses a file by sending its contents to the RPC server.
    pub fn parse_file(
        &self,
        path: &std::path::Path,
    ) -> Result<Vec<ConFrame>, Box<dyn std::error::Error>> {
        let data = crate::fsclass::read_file(path)?;
        self.parse_bytes(&data)
    }

    /// Parses raw file bytes via the RPC server and rebuilds frames from Cap'n Proto.
    ///
    /// # Errors
    ///
    /// A NaN or infinite number that the server refused, in a cell or an atom
    /// row, is a boxed [`ConvertError::Parse`] holding
    /// [`ParseError::NonFiniteValue`]; downcast to read it.
    pub fn parse_bytes(&self, data: &[u8]) -> Result<Vec<ConFrame>, Box<dyn std::error::Error>> {
        self.runtime.block_on(async {
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async {
                    let service = connect_service(&self.endpoint).await?;

                    let mut request = service.parse_frames_request();
                    {
                        let mut parse_request = request.get().init_req();
                        set_compatibility_stamp(parse_request.reborrow().init_compatibility());
                        parse_request.set_file_contents(data);
                    }
                    let response = request.send().promise.await.map_err(remote_error)?;
                    let result = response.get()?.get_result()?;
                    validate_compatibility_stamp(result.get_compatibility()?)?;
                    let frame_data_list = result.get_frames()?;

                    let mut frames = Vec::with_capacity(frame_data_list.len() as usize);
                    for i in 0..frame_data_list.len() {
                        frames.push(
                            frame_from_reader(frame_data_list.get(i))
                                .map_err(|e| e.in_frame(u64::from(i)))?,
                        );
                    }
                    Ok(frames)
                })
                .await
        })
    }

    /// Writes frames by sending Cap'n Proto `ConFrameData` to the server.
    ///
    /// # Errors
    ///
    /// A frame with a NaN or infinite cell is refused before anything is sent,
    /// as a boxed [`ConvertError::Parse`] holding
    /// [`ParseError::NonFiniteValue`] that names the field and the frame.
    pub fn write_frames(&self, frames: &[ConFrame]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        self.runtime.block_on(async {
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async {
                    let service = connect_service(&self.endpoint).await?;

                    let mut request = service.write_frames_request();
                    {
                        let mut wr = request.get().init_req();
                        set_compatibility_stamp(wr.reborrow().init_compatibility());
                        let mut list = wr.reborrow().init_frames(frames.len() as u32);
                        for (i, frame) in frames.iter().enumerate() {
                            fill_frame_builder(list.reborrow().get(i as u32), frame)
                                .map_err(|e| e.in_frame(i as u64))?;
                        }
                    }
                    let response = request.send().promise.await.map_err(remote_error)?;
                    let result = response.get()?.get_result()?;
                    validate_compatibility_stamp(result.get_compatibility()?)?;
                    let bytes = result.get_file_contents()?;
                    Ok(bytes.to_vec())
                })
                .await
        })
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::time::Duration;

    const MINIMAL: &str = include_str!("../../resources/conformance/valid/v2_minimal.con");

    #[test]
    fn unix_socket_parse_roundtrip() {
        let _scratch = tempfile::tempdir().unwrap();
        let sock = _scratch
            .path()
            .join(format!("readcon-rpc-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let spec = format!("unix:{}", sock.display());
        let spec_server = spec.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let local = tokio::task::LocalSet::new();
            let _ = rt.block_on(local.run_until(crate::rpc::server::start_server(&spec_server)));
        });
        let started = std::time::Instant::now();
        while !sock.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "unix server did not bind {sock:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let client = RpcClient::new(&spec).expect("client");
        let frames = client.parse_bytes(MINIMAL.as_bytes()).expect("parse");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].atom_data.len(), 1);
        let _ = std::fs::remove_file(&sock);
    }
}
