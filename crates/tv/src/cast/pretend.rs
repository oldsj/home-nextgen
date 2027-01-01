//! A pretend receiver for tests and the example. One visitor at a time, only on this computer.

use std::{io, sync::Arc, time::Duration};

use tokio::{io::split, net::TcpListener, select, sync::watch, task::JoinHandle, time::timeout};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer},
};

use super::{
    Why,
    wire::{self, CONNECTION, HEARTBEAT, RECEIVER, Reply, TV},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    On,
    Standby,
    Missing,
    Silent,
    Cut,
}

pub struct PretendTv {
    pub port: u16,
    state: watch::Sender<State>,
    task: JoinHandle<()>,
}

const WAIT: Duration = Duration::from_secs(5);

impl PretendTv {
    /// Port zero picks a free port. The TV starts on.
    pub async fn start(port: u16) -> io::Result<Self> {
        let made = rcgen::generate_simple_self_signed(["localhost".to_owned()])
            .map_err(io::Error::other)?;
        let key = PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key)
            .map_err(io::Error::other)?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let port = listener.local_addr()?.port();
        let (state, changes) = watch::channel(State::On);
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                if let Ok(Ok(stream)) = timeout(WAIT, acceptor.accept(socket)).await {
                    let _ = answer(stream, changes.clone()).await;
                }
            }
        });
        Ok(Self { port, state, task })
    }

    pub fn set(&self, state: State) {
        self.state.send_replace(state);
    }
}

impl Drop for PretendTv {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn answer(
    stream: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    mut changes: watch::Receiver<State>,
) -> Result<(), Why> {
    let (mut reader, mut writer) = split(stream);
    let mut sender = String::new();
    let mut state = *changes.borrow_and_update();
    loop {
        let mut read = std::pin::pin!(wire::read(&mut reader, WAIT));
        let bytes = loop {
            if state == State::Cut {
                return Ok(());
            }
            select! {
                changed = changes.changed() => {
                    changed.map_err(|_| Why::Stopped)?;
                    state = *changes.borrow_and_update();
                    if !sender.is_empty() && !matches!(state, State::Silent | State::Cut) {
                        status(state, 0).send(&mut writer, "*", WAIT).await?;
                    }
                }
                result = &mut read => break result?,
            }
        };
        let msg = wire::decode(&bytes)?;
        if state == State::Silent || msg.to != TV {
            continue;
        }
        let body = wire::body(msg.json.ok_or(Why::Odd)?)?;
        let reply = match (msg.namespace, body.kind.as_str()) {
            (CONNECTION, "CONNECT") => {
                sender = msg.from.to_owned();
                Reply::Ping
            }
            (CONNECTION, "CLOSE") => return Ok(()),
            (HEARTBEAT, "PING") => Reply::Pong,
            (RECEIVER, "GET_STATUS") if sender == msg.from => {
                status(state, body.request_id.ok_or(Why::Odd)?)
            }
            _ => continue,
        };
        reply.send(&mut writer, msg.from, WAIT).await?;
    }
}

fn status(state: State, id: u32) -> Reply {
    Reply::Status(
        id,
        (state != State::Missing).then_some(state == State::Standby),
    )
}
