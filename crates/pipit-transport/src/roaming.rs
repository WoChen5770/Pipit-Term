use std::sync::Mutex;

use pipit_core::{CoreError, CoreResult, TerminalSize, TerminalTransport, TransportOutput};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

pub struct RoamingTerminal {
    protocol: &'static str,
    input: mpsc::Sender<Vec<u8>>,
    size: watch::Sender<TerminalSize>,
    output: Mutex<Option<mpsc::Receiver<TransportOutput>>>,
    stop: CancellationToken,
}

pub(crate) struct Io {
    pub input: mpsc::Receiver<Vec<u8>>,
    pub size: watch::Receiver<TerminalSize>,
    pub output: mpsc::Sender<TransportOutput>,
    pub stop: CancellationToken,
}

impl RoamingTerminal {
    pub(crate) fn new(protocol: &'static str, size: TerminalSize) -> (Self, Io) {
        let (input, commands) = mpsc::channel(128);
        let (size, dimensions) = watch::channel(size);
        let (out, output) = mpsc::channel(128);
        let stop = CancellationToken::new();
        (
            Self {
                protocol,
                input,
                size,
                output: Mutex::new(Some(output)),
                stop: stop.clone(),
            },
            Io {
                input: commands,
                size: dimensions,
                output: out,
                stop,
            },
        )
    }
}

impl TerminalTransport for RoamingTerminal {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        if self.stop.is_cancelled() {
            return Err(CoreError::TransportClosed);
        }
        if data.len() > 32 * 1024 {
            return Err(CoreError::Transport(
                "terminal input exceeds the roaming transport limit".into(),
            ));
        }
        self.input
            .try_send(data.to_vec())
            .map_err(|_| CoreError::Transport("roaming input queue is full or closed".into()))
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        self.size.send(size).map_err(|_| CoreError::TransportClosed)
    }

    fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
        self.output.lock().ok()?.take()
    }

    fn close(&self) -> CoreResult<()> {
        self.stop.cancel();
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        self.protocol
    }
}

impl Drop for RoamingTerminal {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
