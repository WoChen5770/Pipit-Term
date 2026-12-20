use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use pipit_core::{CoreResult, TerminalSize, TerminalTransport, TransportOutput};
use pipit_transport::LocalPtyTransport;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error;

struct Attachment {
    generation: u64,
    transport: Arc<dyn TerminalTransport>,
    cancel: CancellationToken,
}

struct State {
    size: TerminalSize,
    identity: Option<String>,
    generation: u64,
    attached: Option<Attachment>,
    output: Option<mpsc::Sender<TransportOutput>>,
}

async fn forward_output(
    state: &Weak<Mutex<State>>,
    generation: u64,
    output: &mpsc::Sender<TransportOutput>,
    message: TransportOutput,
) -> bool {
    let Ok(permit) = output.reserve().await else {
        return false;
    };
    let Some(state) = state.upgrade() else {
        return false;
    };
    let state = state.lock();
    if !state
        .attached
        .as_ref()
        .is_some_and(|active| active.generation == generation)
    {
        return false;
    }
    permit.send(message);
    true
}

pub struct AdbShell {
    state: Arc<Mutex<State>>,
    output: Mutex<Option<mpsc::Receiver<TransportOutput>>>,
}

impl AdbShell {
    pub fn new(size: TerminalSize) -> Self {
        let (output, receiver) = mpsc::channel(128);
        Self {
            state: Arc::new(Mutex::new(State {
                size,
                identity: None,
                generation: 0,
                attached: None,
                output: Some(output),
            })),
            output: Mutex::new(Some(receiver)),
        }
    }

    pub fn begin(&self) -> u64 {
        let mut state = self.state.lock();
        state.generation += 1;
        if let Some(active) = state.attached.take() {
            active.cancel.cancel();
            let _ = active.transport.close();
        }
        state.generation
    }

    pub fn set_identity(&self, identity: String) {
        self.state.lock().identity = Some(identity);
    }

    pub fn attach(
        &self,
        generation: u64,
        transport: Arc<LocalPtyTransport>,
        runtime: &Handle,
        ended: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> CoreResult<()> {
        self.attach_transport(generation, transport, runtime, ended)
    }

    fn attach_transport(
        &self,
        generation: u64,
        transport: Arc<dyn TerminalTransport>,
        runtime: &Handle,
        ended: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> CoreResult<()> {
        let mut state = self.state.lock();
        if state.output.is_none() || state.generation != generation || state.attached.is_some() {
            let _ = transport.close();
            return Err(error("ADB shell attempt is no longer active"));
        }
        let output = state.output.as_ref().unwrap().clone();
        let mut receiver = match transport.take_output_rx() {
            Some(receiver) => receiver,
            None => {
                let _ = transport.close();
                return Err(error("ADB shell output is unavailable"));
            }
        };
        if let Err(error) = transport.resize(state.size) {
            let _ = transport.close();
            return Err(error);
        }
        let cancel = CancellationToken::new();
        state.attached = Some(Attachment {
            generation,
            transport,
            cancel: cancel.clone(),
        });
        drop(state);
        let weak = Arc::downgrade(&self.state);
        runtime.spawn(async move {
            let forwarding = async {
                let code = loop {
                    match receiver.recv().await {
                        Some(TransportOutput::Data(bytes)) => {
                            if !forward_output(
                                &weak,
                                generation,
                                &output,
                                TransportOutput::Data(bytes),
                            )
                            .await
                            {
                                break None;
                            }
                        }
                        Some(TransportOutput::Exited(code)) => break code,
                        Some(TransportOutput::Detached) | None => break None,
                    }
                };
                forward_output(&weak, generation, &output, TransportOutput::Detached).await;
                if let Some(state) = weak.upgrade() {
                    let active = {
                        let mut state = state.lock();
                        if !state
                            .attached
                            .as_ref()
                            .is_some_and(|active| active.generation == generation)
                        {
                            return;
                        }
                        state.attached.take()
                    };
                    if let Some(active) = active {
                        let _ = active.transport.close();
                    }
                    ended(code);
                }
            };
            tokio::select! { biased; _ = cancel.cancelled() => {}, _ = forwarding => {} }
        });
        Ok(())
    }
}

impl TerminalTransport for AdbShell {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        let state = self.state.lock();
        state
            .attached
            .as_ref()
            .ok_or_else(|| error("ADB shell is not connected"))?
            .transport
            .write(data)
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        if size.cols == 0 || size.rows == 0 {
            return Err(pipit_core::CoreError::InvalidDimensions {
                cols: size.cols,
                rows: size.rows,
            });
        }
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
        let active = {
            let mut state = self.state.lock();
            state.generation += 1;
            state.output.take();
            state.attached.take()
        };
        if let Some(active) = active {
            active.cancel.cancel();
            active.transport.close()?;
        }
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "ADB"
    }

    fn connection_identity(&self) -> Option<String> {
        self.state.lock().identity.clone()
    }
}

impl Drop for AdbShell {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Transport {
        output: Mutex<Option<mpsc::Receiver<TransportOutput>>>,
        sizes: Mutex<Vec<TerminalSize>>,
        writes: Mutex<Vec<Vec<u8>>>,
        closed: AtomicBool,
    }

    impl Transport {
        fn new() -> (Arc<Self>, mpsc::Sender<TransportOutput>) {
            let (sender, receiver) = mpsc::channel(8);
            (
                Arc::new(Self {
                    output: Mutex::new(Some(receiver)),
                    sizes: Mutex::new(Vec::new()),
                    writes: Mutex::new(Vec::new()),
                    closed: AtomicBool::new(false),
                }),
                sender,
            )
        }
    }

    impl TerminalTransport for Transport {
        fn write(&self, data: &[u8]) -> CoreResult<()> {
            self.writes.lock().push(data.to_vec());
            Ok(())
        }
        fn resize(&self, size: TerminalSize) -> CoreResult<()> {
            self.sizes.lock().push(size);
            Ok(())
        }
        fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
            self.output.lock().take()
        }
        fn close(&self) -> CoreResult<()> {
            self.closed.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "ADB"
        }
    }

    #[tokio::test]
    async fn shell_keeps_output_for_retry_and_applies_current_size() {
        let shell = AdbShell::new(TerminalSize::default());
        let mut output = shell.take_output_rx().unwrap();
        assert!(shell.write(b"queued").is_err());
        shell.resize(TerminalSize::new(120, 40)).unwrap();
        let generation = shell.begin();
        let (transport, sender) = Transport::new();
        let (ended, result) = tokio::sync::oneshot::channel();
        shell
            .attach_transport(
                generation,
                transport.clone(),
                &Handle::current(),
                move |code| {
                    let _ = ended.send(code);
                },
            )
            .unwrap();
        assert_eq!(transport.sizes.lock()[0], TerminalSize::new(120, 40));
        shell.write(b"\x03").unwrap();
        sender
            .send(TransportOutput::Data(bytes::Bytes::from_static(
                b"before retry",
            )))
            .await
            .unwrap();
        sender.send(TransportOutput::Exited(Some(0))).await.unwrap();
        assert!(matches!(
            output.recv().await,
            Some(TransportOutput::Data(_))
        ));
        assert_eq!(output.recv().await, Some(TransportOutput::Detached));
        assert_eq!(result.await.unwrap(), Some(0));
        assert!(transport.closed.load(Ordering::SeqCst));
        let generation = shell.begin();
        let (retry, sender) = Transport::new();
        shell
            .attach_transport(generation, retry.clone(), &Handle::current(), |_| {})
            .unwrap();
        sender
            .send(TransportOutput::Data(bytes::Bytes::from_static(
                b"after retry",
            )))
            .await
            .unwrap();
        assert_eq!(
            output.recv().await,
            Some(TransportOutput::Data(bytes::Bytes::from_static(
                b"after retry"
            )))
        );
        shell.close().unwrap();
        assert!(retry.closed.load(Ordering::SeqCst));
        assert!(shell.local_shell_program().is_none());
    }

    #[tokio::test]
    async fn stale_and_closed_attempts_close_the_late_transport() {
        let shell = AdbShell::new(TerminalSize::default());
        let stale = shell.begin();
        shell.begin();
        let (late, _sender) = Transport::new();
        assert!(
            shell
                .attach_transport(stale, late.clone(), &Handle::current(), |_| {})
                .is_err()
        );
        assert!(late.closed.load(Ordering::SeqCst));
        let generation = shell.begin();
        shell.close().unwrap();
        let (late, _sender) = Transport::new();
        assert!(
            shell
                .attach_transport(generation, late.clone(), &Handle::current(), |_| {})
                .is_err()
        );
        assert!(late.closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn retry_cancels_an_ending_attachment_blocked_by_full_output() {
        let shell = AdbShell::new(TerminalSize::default());
        let mut output = shell.take_output_rx().unwrap();
        let sender = shell.state.lock().output.as_ref().unwrap().clone();
        for _ in 0..128 {
            sender
                .try_send(TransportOutput::Data(bytes::Bytes::from_static(
                    b"buffered",
                )))
                .unwrap();
        }
        let generation = shell.begin();
        let (old, old_output) = Transport::new();
        let (ended, result) = tokio::sync::oneshot::channel();
        shell
            .attach_transport(generation, old.clone(), &Handle::current(), move |code| {
                let _ = ended.send(code);
            })
            .unwrap();
        old_output
            .send(TransportOutput::Exited(Some(0)))
            .await
            .unwrap();
        tokio::task::yield_now().await;
        let generation = shell.begin();
        assert!(old.closed.load(Ordering::SeqCst));
        let (retry, retry_output) = Transport::new();
        shell
            .attach_transport(generation, retry.clone(), &Handle::current(), |_| {})
            .unwrap();
        for _ in 0..128 {
            assert_eq!(
                output.recv().await,
                Some(TransportOutput::Data(bytes::Bytes::from_static(
                    b"buffered"
                )))
            );
        }
        retry_output
            .send(TransportOutput::Data(bytes::Bytes::from_static(
                b"new attempt",
            )))
            .await
            .unwrap();
        assert_eq!(
            output.recv().await,
            Some(TransportOutput::Data(bytes::Bytes::from_static(
                b"new attempt"
            )))
        );
        assert!(result.await.is_err());
        shell.close().unwrap();
        assert!(retry.closed.load(Ordering::SeqCst));
    }
}
