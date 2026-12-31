use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use pipit_core::{
    CoreError, CoreResult, SerialConfig, SerialFlowControl, SerialParity, TerminalSize,
    TerminalTransport, TransportOutput,
};
use serial2::{CharSize, FlowControl, Parity, SerialPort, Settings, StopBits};
use tokio::sync::mpsc as tokio_mpsc;
use tracing::debug;

/// Discovered serial device entry (prioritizing `/dev/cu.*` callout devices on macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialPortInfo {
    pub path: String,
    pub label: String,
}

/// Enumerate available serial ports, sorting macOS `/dev/cu.*` devices first.
pub fn discover_serial_ports() -> Vec<SerialPortInfo> {
    let mut ports: Vec<SerialPortInfo> = SerialPort::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let path = p.to_string_lossy().into_owned();
            let label = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone());
            SerialPortInfo { path, label }
        })
        .collect();

    ports.sort_by(|a, b| {
        let a_cu = a.path.starts_with("/dev/cu.");
        let b_cu = b.path.starts_with("/dev/cu.");
        b_cu.cmp(&a_cu).then(a.path.cmp(&b.path))
    });
    ports
}

/// Validate a `SerialConfig` before opening the OS device.
pub fn validate_serial_config(cfg: &SerialConfig) -> CoreResult<()> {
    if cfg.port_name.trim().is_empty() {
        return Err(CoreError::Transport(
            "serial port name cannot be empty".to_string(),
        ));
    }
    if cfg.baud_rate == 0 {
        return Err(CoreError::Transport("baud rate must be > 0".to_string()));
    }
    if !(5..=8).contains(&cfg.data_bits) {
        return Err(CoreError::Transport(format!(
            "unsupported data bits: {}",
            cfg.data_bits
        )));
    }
    if cfg.stop_bits != 1 && cfg.stop_bits != 2 {
        return Err(CoreError::Transport(format!(
            "unsupported stop bits: {}",
            cfg.stop_bits
        )));
    }
    Ok(())
}

/// Serial console transport implementing `TerminalTransport` over `serial2`.
pub struct SerialTransport {
    write_tx: Mutex<Option<std_mpsc::SyncSender<Vec<u8>>>>,
    output_rx: Mutex<Option<tokio_mpsc::Receiver<TransportOutput>>>,
    closed: Arc<AtomicBool>,
}

impl SerialTransport {
    pub fn open(cfg: &SerialConfig) -> CoreResult<Self> {
        validate_serial_config(cfg)?;
        let port = SerialPort::open(&cfg.port_name, |mut settings: Settings| {
            settings.set_raw();
            settings.set_baud_rate(cfg.baud_rate)?;
            settings.set_char_size(match cfg.data_bits {
                5 => CharSize::Bits5,
                6 => CharSize::Bits6,
                7 => CharSize::Bits7,
                _ => CharSize::Bits8,
            });
            settings.set_parity(match cfg.parity {
                SerialParity::None => Parity::None,
                SerialParity::Odd => Parity::Odd,
                SerialParity::Even => Parity::Even,
            });
            settings.set_stop_bits(match cfg.stop_bits {
                2 => StopBits::Two,
                _ => StopBits::One,
            });
            settings.set_flow_control(match cfg.flow_control {
                SerialFlowControl::None => FlowControl::None,
                SerialFlowControl::Software => FlowControl::XonXoff,
                SerialFlowControl::Hardware => FlowControl::RtsCts,
            });
            Ok(settings)
        })
        .map_err(|e| CoreError::Transport(format!("open serial {}: {e}", cfg.port_name)))?;
        let mut reader_port = port
            .try_clone()
            .map_err(|e| CoreError::Transport(format!("clone serial handle: {e}")))?;
        let _ = reader_port.set_read_timeout(Duration::from_millis(250));

        let (output_tx, output_rx) = tokio_mpsc::channel(64);
        let (write_tx, write_rx) = std_mpsc::sync_channel::<Vec<u8>>(256);
        let closed = Arc::new(AtomicBool::new(false));

        let w_closed = Arc::clone(&closed);
        thread::Builder::new()
            .name("pipit-serial-writer".to_string())
            .spawn(move || {
                while let Ok(chunk) = write_rx.recv() {
                    if w_closed.load(Ordering::Acquire) {
                        break;
                    }
                    if port.write_all(&chunk).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| CoreError::Transport(format!("spawn serial writer: {e}")))?;

        let r_closed = Arc::clone(&closed);
        thread::Builder::new()
            .name("pipit-serial-reader".to_string())
            .spawn(move || {
                let mut buf = [0_u8; 4096];
                loop {
                    if r_closed.load(Ordering::Acquire) {
                        break;
                    }
                    match reader_port.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if output_tx
                                .blocking_send(TransportOutput::Data(Bytes::copy_from_slice(
                                    &buf[..n],
                                )))
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::TimedOut
                                    | ErrorKind::WouldBlock
                                    | ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(e) => {
                            debug!("serial read ended (USB unplug or close): {e}");
                            break;
                        }
                    }
                }
                let _ = output_tx.blocking_send(TransportOutput::Exited(None));
            })
            .map_err(|e| CoreError::Transport(format!("spawn serial reader: {e}")))?;

        Ok(Self {
            write_tx: Mutex::new(Some(write_tx)),
            output_rx: Mutex::new(Some(output_rx)),
            closed,
        })
    }
}

impl TerminalTransport for SerialTransport {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        let guard = self
            .write_tx
            .lock()
            .map_err(|_| CoreError::Transport("serial writer lock poisoned".to_string()))?;
        let tx = guard.as_ref().ok_or(CoreError::TransportClosed)?;
        tx.try_send(data.to_vec()).map_err(|err| match err {
            std_mpsc::TrySendError::Full(_) => {
                CoreError::Transport("serial input queue is full".to_string())
            }
            std_mpsc::TrySendError::Disconnected(_) => CoreError::TransportClosed,
        })
    }

    fn resize(&self, _size: TerminalSize) -> CoreResult<()> {
        // Serial consoles have no out-of-band window-size signal.
        Ok(())
    }

    fn take_output_rx(&self) -> Option<tokio_mpsc::Receiver<TransportOutput>> {
        self.output_rx.lock().ok()?.take()
    }

    fn close(&self) -> CoreResult<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        if let Ok(mut tx) = self.write_tx.lock() {
            let _ = tx.take();
        }
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "Serial"
    }
}

impl Drop for SerialTransport {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_config_validation_checks_bounds() {
        let mut cfg = SerialConfig::default();
        assert!(validate_serial_config(&cfg).is_err()); // empty port_name
        cfg.port_name = "/dev/cu.usbserial-0001".to_string();
        assert!(validate_serial_config(&cfg).is_ok());
        cfg.data_bits = 9;
        assert!(validate_serial_config(&cfg).is_err());
    }
}
