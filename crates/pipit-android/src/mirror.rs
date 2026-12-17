use std::ffi::OsString;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use image::{ImageFormat, ImageReader, Limits};
use parking_lot::Mutex;
use pipit_core::{
    CoreResult, DesktopControl, DesktopFrameFormat, DesktopFrameUpdate, DesktopGeometry,
    DesktopInputEvent, DesktopTransport, SessionState,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{Adb, error, valid_serial};

const MIN_CAPTURE_INTERVAL: Duration = Duration::from_millis(120);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_DIMENSION: u32 = 4096;

pub struct AdbMirror {
    geometry: Arc<Mutex<DesktopGeometry>>,
    frames: Mutex<Option<mpsc::Receiver<DesktopFrameUpdate>>>,
    input: mpsc::Sender<Action>,
    press: Mutex<Option<(i32, i32)>>,
    cancel: CancellationToken,
}

enum Action {
    Tap(i32, i32),
    Swipe((i32, i32), (i32, i32)),
    Key(u8),
}

impl AdbMirror {
    pub fn new(
        adb: Adb,
        serial: String,
        runtime: &Handle,
        status: impl Fn(SessionState) + Send + Sync + 'static,
    ) -> CoreResult<Arc<Self>> {
        if !valid_serial(&serial) {
            return Err(error("Invalid ADB device serial"));
        }
        let (frames_tx, frames) = mpsc::channel(1);
        let (input, mut input_rx) = mpsc::channel::<Action>(32);
        let mirror = Arc::new(Self {
            geometry: Arc::new(Mutex::new(DesktopGeometry {
                width: 1,
                height: 1,
                scale_factor: 1,
            })),
            frames: Mutex::new(Some(frames)),
            press: Mutex::new(None),
            cancel: CancellationToken::new(),
            input,
        });
        let capture_cancel = mirror.cancel.clone();
        let geometry = mirror.geometry.clone();
        let capture_adb = adb.clone();
        let capture_serial = serial.clone();
        runtime.spawn(async move {
            let mut interval = tokio::time::interval(MIN_CAPTURE_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let transfer = async {
                let mut first = true;
                loop {
                    interval.tick().await;
                    let data = capture_adb
                        .shell_output(
                            &capture_serial,
                            "screencap -p",
                            32 * 1024 * 1024,
                            CAPTURE_TIMEOUT,
                        )
                        .await?;
                    let frame = tokio::task::spawn_blocking(move || decode_frame(data))
                        .await
                        .map_err(|_| error("Could not decode the Android screen"))??;
                    *geometry.lock() = DesktopGeometry {
                        width: frame.width,
                        height: frame.height,
                        scale_factor: 1,
                    };
                    match frames_tx.try_send(frame) {
                        Ok(()) if first => {
                            status(SessionState::Running);
                            first = false;
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            return Ok::<(), pipit_core::CoreError>(());
                        }
                        _ => {}
                    }
                }
            };
            tokio::select! {
                _ = capture_cancel.cancelled() => {}
                result = transfer => {
                    if let Err(error) = result {
                        status(SessionState::Disconnected { reason: Some(error.to_string()) });
                    }
                    capture_cancel.cancel();
                }
            }
        });
        let input_cancel = mirror.cancel.clone();
        runtime.spawn(async move {
            let send = async {
                while let Some(action) = input_rx.recv().await {
                    let _ = adb.input(&serial, action.arguments()).await;
                }
            };
            tokio::select! {
                _ = input_cancel.cancelled() => {}
                _ = send => {}
            }
        });
        Ok(mirror)
    }

    fn send(&self, action: Action) -> CoreResult<()> {
        self.input
            .try_send(action)
            .map_err(|_| error("ADB input is busy or disconnected"))
    }
}

impl Action {
    fn arguments(self) -> Vec<OsString> {
        let args: Vec<String> = match self {
            Self::Tap(x, y) => vec!["tap".into(), x.to_string(), y.to_string()],
            Self::Swipe((x1, y1), (x2, y2)) => vec![
                "swipe".into(),
                x1.to_string(),
                y1.to_string(),
                x2.to_string(),
                y2.to_string(),
                "240".into(),
            ],
            Self::Key(code) => vec!["keyevent".into(), code.to_string()],
        };
        args.into_iter().map(Into::into).collect()
    }
}

fn decode_frame(data: Vec<u8>) -> CoreResult<DesktopFrameUpdate> {
    let read = |data| ImageReader::with_format(Cursor::new(data), ImageFormat::Png);
    let (width, height) = read(data.as_slice())
        .into_dimensions()
        .map_err(|_| error("ADB did not return a screen image"))?;
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || width * height > 9_000_000
    {
        return Err(error(
            "Android screen dimensions exceed the supported limit",
        ));
    }
    let mut reader = read(&data);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    let pixels = reader
        .decode()
        .map_err(|_| error("Could not decode Android screen image"))?
        .into_rgba8()
        .into_raw()
        .into();
    Ok(DesktopFrameUpdate {
        x: 0,
        y: 0,
        width,
        height,
        format: DesktopFrameFormat::Rgba8,
        pixels,
    })
}

impl DesktopTransport for AdbMirror {
    fn geometry(&self) -> DesktopGeometry {
        *self.geometry.lock()
    }

    fn resize(&self, _geometry: DesktopGeometry) -> CoreResult<()> {
        Ok(())
    }

    fn send_input(&self, event: DesktopInputEvent) -> CoreResult<()> {
        if let DesktopInputEvent::PointerButton {
            button: 1,
            pressed,
            x,
            y,
        } = event
        {
            let geom = *self.geometry.lock();
            let max_x = geom.width.saturating_sub(1).min(i32::MAX as u32) as i32;
            let max_y = geom.height.saturating_sub(1).min(i32::MAX as u32) as i32;
            let cx = x.clamp(0, max_x);
            let cy = y.clamp(0, max_y);
            if pressed {
                *self.press.lock() = Some((cx, cy));
            } else if let Some(from) = self.press.lock().take() {
                let action = if from.0.abs_diff(cx) + from.1.abs_diff(cy) > 12 {
                    Action::Swipe(from, (cx, cy))
                } else {
                    Action::Tap(cx, cy)
                };
                self.send(action)?;
            }
        }
        Ok(())
    }

    fn controls(&self) -> &'static [DesktopControl] {
        use DesktopControl::*;
        &[Back, Home, Recents, Power, VolumeDown, VolumeUp]
    }

    fn activate_control(&self, control: DesktopControl) -> CoreResult<()> {
        let code = match control {
            DesktopControl::Back => 4,
            DesktopControl::Home => 3,
            DesktopControl::Recents => 187,
            DesktopControl::Power => 26,
            DesktopControl::VolumeDown => 25,
            DesktopControl::VolumeUp => 24,
        };
        self.send(Action::Key(code))
    }

    fn take_frame_rx(&self) -> Option<mpsc::Receiver<DesktopFrameUpdate>> {
        self.frames.lock().take()
    }

    fn close(&self) -> CoreResult<()> {
        self.cancel.cancel();
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "ADB"
    }
}

impl Drop for AdbMirror {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
