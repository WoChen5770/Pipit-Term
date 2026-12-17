//! tmux control mode over an existing SSH terminal stream.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use parking_lot::Mutex;
use pipit_core::{CoreError, CoreResult, TerminalSize, TerminalTransport, TransportOutput};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

const START: &[u8] = b"\x1bP1000p";
const END: &[u8] = b"\x1b\\";
const CONTROL_LINE_LIMIT: usize = 256 * 1024;
const MAX_PANES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    Pane {
        id: u32,
        cols: u16,
        rows: u16,
    },
    Split {
        horizontal: bool,
        children: Vec<Layout>,
    },
}

impl Layout {
    pub fn topology_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pane { id: a, .. }, Self::Pane { id: b, .. }) => a == b,
            (
                Self::Split {
                    horizontal: a,
                    children: left,
                },
                Self::Split {
                    horizontal: b,
                    children: right,
                },
            ) => {
                a == b
                    && left.len() == right.len()
                    && left.iter().zip(right).all(|(a, b)| a.topology_eq(b))
            }
            _ => false,
        }
    }

    pub fn first_pane(&self) -> u32 {
        match self {
            Self::Pane { id, .. } => *id,
            Self::Split { children, .. } => children[0].first_pane(),
        }
    }

    pub fn panes(&self, output: &mut Vec<(u32, TerminalSize)>) {
        match self {
            Self::Pane { id, cols, rows } => output.push((*id, TerminalSize::new(*cols, *rows))),
            Self::Split { children, .. } => {
                for child in children {
                    child.panes(output);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxWindow {
    pub id: u32,
    pub name: String,
    pub layout: Layout,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TmuxSnapshot {
    pub connected: bool,
    pub active_window: Option<u32>,
    pub windows: Vec<TmuxWindow>,
}

pub struct TmuxController {
    state: Mutex<State>,
    updates: watch::Sender<TmuxSnapshot>,
}

#[derive(Default)]
struct State {
    link: Option<(Uuid, Arc<dyn TerminalTransport>)>,
    target: Option<u32>,
    windows: BTreeMap<u32, TmuxWindow>,
    active_window: Option<u32>,
    pane_output: HashMap<u32, mpsc::Sender<TransportOutput>>,
    pending: VecDeque<Request>,
    current: Option<Response>,
    typed_line: Vec<u8>,
    dirty_line: bool,
    expected_until: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Windows,
    Capture(u32),
    Ignore,
}

struct Response {
    identity: (u64, u64),
    request: Request,
    lines: Vec<Vec<u8>>,
    bytes: usize,
}

impl TmuxController {
    pub(crate) fn new() -> Arc<Self> {
        let (updates, _) = watch::channel(TmuxSnapshot::default());
        Arc::new(Self {
            state: Mutex::new(State::default()),
            updates,
        })
    }

    pub fn updates(&self) -> watch::Receiver<TmuxSnapshot> {
        self.updates.subscribe()
    }

    pub fn open_pane(self: &Arc<Self>, id: u32) -> Arc<TmuxPane> {
        let (send, output) = mpsc::channel(128);
        let mut state = self.state.lock();
        state.pane_output.insert(id, send);
        request(
            &mut state,
            &format!("capture-pane -p -e -t %{id}\n"),
            Request::Capture(id),
        );
        Arc::new(TmuxPane {
            controller: self.clone(),
            id,
            output: Mutex::new(Some(output)),
        })
    }

    fn publish(&self, state: &State) {
        let latest = TmuxSnapshot {
            connected: state.link.is_some(),
            active_window: state.active_window,
            windows: state.windows.values().cloned().collect(),
        };
        self.updates.send_if_modified(|snapshot| {
            if *snapshot == latest {
                return false;
            }
            *snapshot = latest;
            true
        });
    }

    pub(crate) fn observe_input(&self, input: &[u8]) {
        let mut state = self.state.lock();
        if state.link.is_some() {
            return;
        }
        for &byte in input {
            match byte {
                b'\r' | b'\n' => {
                    if !state.dirty_line && is_attach(&state.typed_line) {
                        state.expected_until = Some(Instant::now() + Duration::from_secs(12));
                    }
                    state.typed_line.clear();
                    state.dirty_line = false;
                }
                0x08 | 0x7f => {
                    state.typed_line.pop();
                }
                0x15 | 0x03 => {
                    state.typed_line.clear();
                    state.dirty_line = false;
                }
                b' '..=b'~' if state.typed_line.len() < 512 => state.typed_line.push(byte),
                _ => state.dirty_line = true,
            }
        }
    }

    pub(crate) fn expecting(&self) -> bool {
        self.state
            .lock()
            .expected_until
            .is_some_and(|deadline| Instant::now() < deadline)
    }

    pub(crate) fn reattach(&self, transport: &dyn TerminalTransport) {
        let mut state = self.state.lock();
        if state.link.is_none()
            && let Some(target) = state.target
        {
            state.expected_until = Some(Instant::now() + Duration::from_secs(12));
            let _ = transport.write(format!("tmux -CC attach-session -t '${target}'\r").as_bytes());
        }
    }

    pub(crate) fn start(&self, generation: Uuid, transport: Arc<dyn TerminalTransport>) {
        let mut state = self.state.lock();
        state.link = Some((generation, transport));
        state.pending.clear();
        state.current = None;
        state.expected_until = None;
        self.publish(&state);
    }

    pub(crate) fn end(&self, generation: Uuid, explicit: bool) {
        let mut state = self.state.lock();
        if state
            .link
            .as_ref()
            .is_some_and(|(active, _)| *active == generation)
        {
            state.link = None;
            state.pending.clear();
            state.current = None;
            if explicit {
                state.target = None;
                state.windows.clear();
                state.active_window = None;
            }
            self.publish(&state);
        }
    }

    pub(crate) fn line(&self, generation: Uuid, raw: &[u8]) {
        let mut state = self.state.lock();
        if !state
            .link
            .as_ref()
            .is_some_and(|(active, _)| *active == generation)
        {
            return;
        }
        if let Some(identity) = response_identity(raw, b"%begin ") {
            state.current = Some(Response {
                identity,
                request: state.pending.pop_front().unwrap_or(Request::Ignore),
                lines: Vec::new(),
                bytes: 0,
            });
            return;
        }
        if let Some(response) = state.current.as_mut() {
            let completed = response_identity(raw, b"%end ") == Some(response.identity);
            let failed = response_identity(raw, b"%error ") == Some(response.identity);
            if completed || failed {
                let response = state.current.take().unwrap();
                if completed {
                    self.complete(&mut state, response);
                }
            } else if response.request != Request::Ignore
                && response.bytes + raw.len() <= 1024 * 1024
            {
                response.bytes += raw.len().max(1);
                response.lines.push(raw.to_vec());
            }
            return;
        }
        if let Some(raw) = raw
            .strip_prefix(b"%output ")
            .or_else(|| raw.strip_prefix(b"%extended-output "))
        {
            if let Some((pane, data)) = pane_output(raw) {
                deliver(&state, pane, data);
            }
            return;
        }
        let Ok(raw) = std::str::from_utf8(raw) else {
            return;
        };
        let mut words = raw.split_ascii_whitespace();
        match words.next().unwrap_or_default() {
            "%session-changed" => {
                state.target = words.next().and_then(|target| parse_id(target, '$'));
                list_windows(&mut state);
            }
            "%layout-change" => {
                if let (Some(window), Some(layout)) = (
                    words.next().and_then(|id| parse_id(id, '@')),
                    words.next().and_then(parse_layout),
                ) {
                    if let Some(record) = state.windows.get_mut(&window) {
                        record.layout = layout;
                        self.publish(&state);
                    } else {
                        list_windows(&mut state);
                    }
                }
            }
            "%window-add" | "%window-renamed" | "%unlinked-window-add" | "%windows-changed" => {
                list_windows(&mut state);
            }
            "%window-close" => {
                if let Some(id) = words.next().and_then(|id| parse_id(id, '@')) {
                    state.windows.remove(&id);
                    self.publish(&state);
                }
            }
            "%session-window-changed" => {
                if words.next().and_then(|id| parse_id(id, '$')) == state.target {
                    state.active_window = words.next().and_then(|id| parse_id(id, '@'));
                    self.publish(&state);
                }
            }
            _ => {}
        }
    }

    fn complete(&self, state: &mut State, response: Response) {
        match response.request {
            Request::Windows => {
                let mut next = BTreeMap::new();
                let mut active = None;
                for line in response.lines.iter().take(64) {
                    let Ok(line) = std::str::from_utf8(line) else {
                        continue;
                    };
                    let mut fields = line.splitn(4, '\t');
                    let Some(id) = fields.next().and_then(|id| parse_id(id, '@')) else {
                        continue;
                    };
                    let name = fields
                        .next()
                        .unwrap_or("tmux")
                        .chars()
                        .filter(|ch| !ch.is_control())
                        .take(120)
                        .collect();
                    let Some(layout) = fields.next().and_then(parse_layout) else {
                        continue;
                    };
                    if fields.next() == Some("1") {
                        active = Some(id);
                    }
                    next.insert(id, TmuxWindow { id, name, layout });
                }
                state.windows = next;
                state.active_window = active.or_else(|| state.windows.keys().next().copied());
                self.publish(state);
                let panes = state.pane_output.keys().copied().collect::<Vec<_>>();
                for pane in panes {
                    request(
                        state,
                        &format!("capture-pane -p -e -t %{pane}\n"),
                        Request::Capture(pane),
                    );
                }
            }
            Request::Capture(pane) => {
                let mut frame = b"\x1b[H\x1b[2J".to_vec();
                let mut lines = response.lines.iter().peekable();
                while let Some(line) = lines.next() {
                    frame.extend(line);
                    if lines.peek().is_some() {
                        frame.extend(b"\r\n");
                    }
                }
                deliver(state, pane, frame);
            }
            Request::Ignore => {}
        }
    }

    pub fn select_pane(&self, pane: u32) {
        let mut state = self.state.lock();
        let mut window = None;
        for record in state.windows.values() {
            let mut panes = Vec::new();
            record.layout.panes(&mut panes);
            if panes.iter().any(|(id, _)| *id == pane) {
                window = Some(record.id);
                break;
            }
        }
        if let Some(window) = window {
            if state.active_window != Some(window) {
                request(
                    &mut state,
                    &format!("select-window -t @{window}\n"),
                    Request::Ignore,
                );
            }
            request(
                &mut state,
                &format!("select-pane -t %{pane}\n"),
                Request::Ignore,
            );
        }
    }
}

pub struct TmuxPane {
    controller: Arc<TmuxController>,
    id: u32,
    output: Mutex<Option<mpsc::Receiver<TransportOutput>>>,
}

impl TerminalTransport for TmuxPane {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        use std::fmt::Write as _;
        let mut state = self.controller.state.lock();
        for bytes in data.chunks(256) {
            let mut command = format!("send-keys -H -t %{}", self.id);
            for byte in bytes {
                let _ = write!(command, " {byte:02x}");
            }
            command.push('\n');
            if !request(&mut state, &command, Request::Ignore) {
                return Err(CoreError::Transport(
                    "tmux control stream is disconnected or busy".into(),
                ));
            }
        }
        Ok(())
    }

    fn resize(&self, _size: TerminalSize) -> CoreResult<()> {
        Ok(())
    }

    fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
        self.output.lock().take()
    }

    fn close(&self) -> CoreResult<()> {
        self.controller.state.lock().pane_output.remove(&self.id);
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "tmux"
    }
}

fn request(state: &mut State, command: &str, kind: Request) -> bool {
    if state.pending.len() >= 256 {
        return false;
    }
    if let Some((_, terminal)) = &state.link
        && terminal.write(command.as_bytes()).is_ok()
    {
        state.pending.push_back(kind);
        true
    } else {
        false
    }
}

fn list_windows(state: &mut State) {
    if !state.pending.contains(&Request::Windows) {
        request(
            state,
            "list-windows -F '#{window_id}\t#{window_name}\t#{window_layout}\t#{window_active}'\n",
            Request::Windows,
        );
    }
}

fn deliver(state: &State, pane: u32, data: Vec<u8>) {
    if let Some(output) = state.pane_output.get(&pane) {
        let _ = output.try_send(TransportOutput::Data(data.into()));
    }
}

fn is_attach(input: &[u8]) -> bool {
    let Ok(input) = std::str::from_utf8(input) else {
        return false;
    };
    let mut words = input.split_ascii_whitespace();
    words.next() == Some("tmux")
        && words.next() == Some("-CC")
        && words
            .next()
            .is_none_or(|verb| matches!(verb, "attach" | "attach-session" | "new" | "new-session"))
}

fn response_identity(input: &[u8], prefix: &[u8]) -> Option<(u64, u64)> {
    let mut words = std::str::from_utf8(input.strip_prefix(prefix)?)
        .ok()?
        .split_ascii_whitespace();
    Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?))
}

fn parse_id(input: &str, prefix: char) -> Option<u32> {
    input.strip_prefix(prefix)?.parse().ok()
}

fn pane_output(input: &[u8]) -> Option<(u32, Vec<u8>)> {
    let space = input.iter().position(|&byte| byte == b' ')?;
    let id = parse_id(std::str::from_utf8(&input[..space]).ok()?, '%')?;
    let tail = &input[space + 1..];
    Some((id, decode_output(tail)))
}

fn decode_output(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut remaining = bytes;
    while let Some((&first, rest)) = remaining.split_first() {
        if first == b'\\'
            && let Some([a, b, c]) = rest.first_chunk::<3>().copied()
            && a <= b'3'
            && [a, b, c].iter().all(|digit| (b'0'..=b'7').contains(digit))
        {
            result.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            remaining = &rest[3..];
        } else {
            result.push(first);
            remaining = rest;
        }
    }
    result
}

fn parse_layout(layout: &str) -> Option<Layout> {
    let (checksum, contents) = layout.split_once(',')?;
    if checksum.len() != 4 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut parser = LayoutParser {
        bytes: contents.as_bytes(),
        panes: 0,
    };
    let layout = parser.node(0)?;
    parser.bytes.is_empty().then_some(layout)
}

struct LayoutParser<'a> {
    bytes: &'a [u8],
    panes: usize,
}

impl LayoutParser<'_> {
    fn number(&mut self) -> Option<u32> {
        let digits = self
            .bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let (digits, rest) = self.bytes.split_at(digits);
        self.bytes = rest;
        std::str::from_utf8(digits).ok()?.parse().ok()
    }

    fn next(&mut self) -> Option<u8> {
        let (&byte, rest) = self.bytes.split_first()?;
        self.bytes = rest;
        Some(byte)
    }

    fn expect(&mut self, value: u8) -> Option<()> {
        (self.next()? == value).then_some(())
    }

    fn node(&mut self, depth: usize) -> Option<Layout> {
        if depth > 16 || self.panes >= MAX_PANES {
            return None;
        }
        let cols = u16::try_from(self.number()?).ok()?.max(2);
        self.expect(b'x')?;
        let rows = u16::try_from(self.number()?).ok()?.max(1);
        self.expect(b',')?;
        self.number()?;
        self.expect(b',')?;
        self.number()?;
        match self.next()? {
            b',' => {
                let id = self.number()?;
                self.panes += 1;
                Some(Layout::Pane { id, cols, rows })
            }
            bracket @ (b'{' | b'[') => {
                let mut children = vec![self.node(depth + 1)?];
                while self.bytes.first() == Some(&b',') {
                    self.next()?;
                    children.push(self.node(depth + 1)?);
                }
                self.expect(if bracket == b'{' { b'}' } else { b']' })?;
                Some(Layout::Split {
                    horizontal: bracket == b'{',
                    children,
                })
            }
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    buffered: Vec<u8>,
    active: bool,
}

impl Decoder {
    pub(crate) fn feed(
        &mut self,
        data: Bytes,
        controller: &TmuxController,
        generation: Uuid,
        transport: &Arc<dyn TerminalTransport>,
    ) -> Bytes {
        if !self.active && self.buffered.is_empty() && !controller.expecting() {
            return data;
        }
        self.buffered.extend_from_slice(&data);
        let mut plain = Vec::new();
        loop {
            if !self.active {
                if controller.expecting()
                    && let Some(start) = self
                        .buffered
                        .windows(START.len())
                        .position(|bytes| bytes == START)
                {
                    plain.extend(self.buffered.drain(..start));
                    self.buffered.drain(..START.len());
                    self.active = true;
                    controller.start(generation, transport.clone());
                } else {
                    let hold = if controller.expecting() {
                        (1..START.len())
                            .rev()
                            .find(|&n| self.buffered.ends_with(&START[..n]))
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    plain.extend(self.buffered.drain(..self.buffered.len() - hold));
                    break;
                }
            }
            let end = self
                .buffered
                .windows(END.len())
                .position(|bytes| bytes == END);
            let line = self.buffered.iter().position(|byte| *byte == b'\n');
            if end.is_some_and(|end| line.is_none_or(|line| end < line)) {
                self.buffered.drain(..end.unwrap() + END.len());
                self.active = false;
                controller.end(generation, true);
            } else if let Some(line) = line {
                let line: Vec<_> = self.buffered.drain(..=line).collect();
                let line = line
                    .strip_suffix(b"\r\n")
                    .or_else(|| line.strip_suffix(b"\n"))
                    .unwrap_or(&line);
                if let Some(raw) = line.strip_prefix(b"%extended-output ")
                    && let Some((prefix, output)) = std::str::from_utf8(raw)
                        .ok()
                        .and_then(|raw| raw.split_once(" : "))
                {
                    let pane = prefix
                        .split_ascii_whitespace()
                        .next()
                        .and_then(|id| parse_id(id, '%'));
                    if let Some(pane) = pane {
                        let state = controller.state.lock();
                        deliver(&state, pane, decode_output(output.as_bytes()));
                    }
                } else {
                    controller.line(generation, line);
                }
            } else {
                if self.buffered.len() > CONTROL_LINE_LIMIT {
                    self.buffered.clear();
                }
                break;
            }
        }
        plain.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_layout_and_octal_terminal_data() {
        let layout =
            parse_layout("abcd,80x24,0,0{40x24,0,0,1,39x24,41,0[39x12,41,0,2,39x11,41,13,3]}")
                .unwrap();
        assert_eq!(layout.first_pane(), 1);
        let mut panes = Vec::new();
        layout.panes(&mut panes);
        assert_eq!(
            panes.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(
            decode_output(br"\033[31mhello\015\134"),
            b"\x1b[31mhello\r\\"
        );
        assert!(parse_layout("abcd,80x24,0,0{invalid").is_none());
    }
}

#[cfg(all(test, unix))]
mod interoperability {
    use super::*;
    use crate::{LocalPtyConfig, LocalPtyTransport};

    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    struct Fixture {
        binary: String,
        socket: PathBuf,
        _directory: tempfile::TempDir,
    }

    impl Fixture {
        fn command(&self) -> Command {
            let mut command = Command::new(&self.binary);
            command
                .arg("-S")
                .arg(&self.socket)
                .args(["-f", "/dev/null"]);
            command
        }

        fn attach(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(
                LocalPtyTransport::spawn(LocalPtyConfig::command(
                    &self.binary,
                    vec![
                        "-S".into(),
                        self.socket.display().to_string(),
                        "-CC".into(),
                        "attach-session".into(),
                        "-t".into(),
                        "fixture".into(),
                    ],
                ))
                .unwrap(),
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self
                .command()
                .arg("kill-server")
                .stderr(Stdio::null())
                .status();
        }
    }

    #[tokio::test]
    #[ignore = "requires the upstream tmux executable"]
    async fn tmux_control_enumerates_real_panes_delivers_input_and_reattaches() {
        let directory = tempfile::Builder::new()
            .prefix("pipit-tmux-fixture-")
            .tempdir_in("/tmp")
            .unwrap();
        let fixture = Fixture {
            binary: std::env::var("PIPIT_TEST_TMUX").unwrap_or_else(|_| "tmux".into()),
            socket: directory.path().join("server"),
            _directory: directory,
        };
        assert!(
            fixture
                .command()
                .args([
                    "new-session",
                    "-d",
                    "-s",
                    "fixture",
                    "-x",
                    "80",
                    "-y",
                    "24",
                    "/bin/cat"
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            fixture
                .command()
                .args(["split-window", "-h", "-t", "fixture", "/bin/cat"])
                .status()
                .unwrap()
                .success()
        );
        let controller = TmuxController::new();
        let mut remote_pane = None;
        for iteration in 0..2 {
            let terminal = fixture.attach();
            let mut output = terminal.take_output_rx().unwrap();
            controller.observe_input(b"tmux -CC attach\r");
            let generation = Uuid::new_v4();
            let mut decoder = Decoder::default();
            let mut updates = controller.updates();
            let mut counter = 0;
            tokio::time::timeout(Duration::from_secs(5), async {
                while counter < 2 {
                    let item = output.recv().await.unwrap();
                    let TransportOutput::Data(data) = item else {
                        panic!("tmux exited during attach: {item:?}");
                    };
                    let _ = decoder.feed(data, &controller, generation, &terminal);
                    if updates.has_changed().unwrap() {
                        let snapshot = updates.borrow_and_update();
                        if let Some(window) = snapshot.windows.first() {
                            let mut panes = Vec::new();
                            window.layout.panes(&mut panes);
                            counter = panes.len();
                            if iteration == 0 && remote_pane.is_none() {
                                remote_pane = Some(controller.open_pane(panes[0].0));
                            }
                        }
                    }
                }
            })
            .await
            .expect("tmux did not enumerate its split panes");
            let pane = remote_pane.as_ref().unwrap();
            // Attach updates the existing pane endpoint while retaining its session.
            let mut pane_output = pane
                .output
                .lock()
                .take()
                .expect("fixture keeps one receiver");
            let command = format!("pipit-tmux-fixture-{iteration}\r");
            pane.write(command.as_bytes()).unwrap();
            let mut echoed = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    tokio::select! {
                        item = output.recv() => {
                            let Some(TransportOutput::Data(data)) = item else { break; };
                            let _ = decoder.feed(data, &controller, generation, &terminal);
                        }
                        item = pane_output.recv() => {
                            let Some(TransportOutput::Data(data)) = item else { break; };
                            echoed.extend_from_slice(&data);
                            if echoed.windows(command.len() - 1).any(|text| text == &command.as_bytes()[..command.len() - 1]) {
                                break;
                            }
                        }
                    }
                }
            }).await.unwrap_or_else(|_| panic!("tmux did not echo input: {echoed:?}"));
            assert!(
                echoed
                    .windows(command.len() - 1)
                    .any(|text| text == &command.as_bytes()[..command.len() - 1])
            );
            *pane.output.lock() = Some(pane_output);
            controller.end(generation, false);
            terminal.close().unwrap();
        }
    }
}
