use std::sync::Arc;

use parking_lot::Mutex;
use pipit_core::{CoreError, CoreResult, TerminalSize, TerminalTransport, TransportOutput};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::SshTransport;
use crate::tmux::{Decoder as TmuxDecoder, TmuxController};

struct Attachment {
    id: Uuid,
    transport: Arc<SshTransport>,
    cancel: CancellationToken,
}

struct State {
    size: TerminalSize,
    attached: Option<Attachment>,
    output: Option<mpsc::Sender<TransportOutput>>,
}

/// The lifetime of a terminal view can span several explicitly verified SSH shells.
pub struct SshShell {
    state: Arc<Mutex<State>>,
    output: Mutex<Option<mpsc::Receiver<TransportOutput>>>,
    tmux: Arc<TmuxController>,
}

impl SshShell {
    pub fn new(size: TerminalSize) -> Self {
        let (output, receiver) = mpsc::channel(128);
        Self {
            state: Arc::new(Mutex::new(State {
                size,
                attached: None,
                output: Some(output),
            })),
            output: Mutex::new(Some(receiver)),
            tmux: TmuxController::new(),
        }
    }

    pub fn tmux(&self) -> &Arc<TmuxController> {
        &self.tmux
    }

    pub fn size(&self) -> TerminalSize {
        self.state.lock().size
    }

    pub fn attach(
        &self,
        id: Uuid,
        transport: Arc<SshTransport>,
        handle: &Handle,
        detached: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> CoreResult<()> {
        let mut state = self.state.lock();
        let output = state
            .output
            .clone()
            .ok_or_else(|| CoreError::Transport("SSH pane is closed".into()))?;
        if state.attached.is_some() {
            return Err(CoreError::Transport("SSH pane already has a shell".into()));
        }
        let mut receiver = transport
            .take_output_rx()
            .ok_or_else(|| CoreError::Transport("SSH shell output is unavailable".into()))?;
        let _ = transport.resize(state.size);
        let cancel = CancellationToken::new();
        let tmux = self.tmux.clone();
        let tmux_transport: Arc<dyn TerminalTransport> = transport.clone();
        state.attached = Some(Attachment {
            id,
            transport,
            cancel: cancel.clone(),
        });
        drop(state);

        let state = Arc::downgrade(&self.state);
        handle.spawn(async move {
            tmux.reattach(tmux_transport.as_ref());
            let mut decoder = TmuxDecoder::default();
            let ended = async {
                let code = loop {
                    match receiver.recv().await {
                        Some(TransportOutput::Data(bytes)) => {
                            let bytes = decoder.feed(bytes, &tmux, id, &tmux_transport);
                            if !bytes.is_empty()
                                && output.send(TransportOutput::Data(bytes)).await.is_err()
                            {
                                return;
                            }
                        }
                        Some(TransportOutput::Exited(code)) => break code,
                        Some(TransportOutput::Detached) | None => break None,
                    }
                };
                tmux.end(id, false);
                let _ = output.send(TransportOutput::Detached).await;
                if let Some(state) = state.upgrade() {
                    let attachment = {
                        let mut state = state.lock();
                        if !state
                            .attached
                            .as_ref()
                            .is_some_and(|active| active.id == id)
                        {
                            return;
                        }
                        state.attached.take()
                    };
                    drop(attachment);
                    detached(code);
                }
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {}
                _ = ended => {}
            }
            tmux.end(id, false);
        });
        Ok(())
    }

    pub fn detach(&self) {
        let (attachment, output) = {
            let mut state = self.state.lock();
            (state.attached.take(), state.output.clone())
        };
        if attachment.is_some() {
            close_attachment(attachment);
            if let Some(output) = output {
                let _ = output.try_send(TransportOutput::Detached);
            }
        }
    }
}

fn close_attachment(attachment: Option<Attachment>) {
    if let Some(attachment) = attachment {
        attachment.cancel.cancel();
        let _ = attachment.transport.close();
    }
}

impl TerminalTransport for SshShell {
    fn stream_endpoint(&self) -> Option<Arc<dyn TerminalTransport>> {
        self.state
            .lock()
            .attached
            .as_ref()
            .map(|active| active.transport.clone() as Arc<dyn TerminalTransport>)
    }

    fn write(&self, data: &[u8]) -> CoreResult<()> {
        let state = self.state.lock();
        let active = state
            .attached
            .as_ref()
            .ok_or_else(|| CoreError::Transport("SSH shell is disconnected".into()))?;
        active.transport.write(data)?;
        self.tmux.observe_input(data);
        Ok(())
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        let mut state = self.state.lock();
        state.size = size;
        if let Some(active) = &state.attached {
            active.transport.resize(size)?;
        }
        Ok(())
    }

    fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
        self.output.lock().take()
    }

    fn close(&self) -> CoreResult<()> {
        let attachment = {
            let mut state = self.state.lock();
            state.output.take();
            state.attached.take()
        };
        close_attachment(attachment);
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "SSH"
    }
}
