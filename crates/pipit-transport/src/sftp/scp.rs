use std::collections::VecDeque;

use russh::{Channel, ChannelMsg, client};

use super::*;

const COMMAND_LIMIT: usize = 16 * 1024 * 1024;
const HEADER_LIMIT: usize = 8192;
const IO_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct ScpService {
    connection: SshConnectionHandle,
}

fn failure(error: impl std::fmt::Display) -> TransferError {
    TransferError::failed("SCP", error)
}

fn core(error: impl std::fmt::Display) -> CoreError {
    CoreError::Transport(format!("SCP: {error}"))
}

fn quote(value: &str) -> CoreResult<String> {
    if value.contains('\0') {
        return Err(core("paths cannot contain NUL"));
    }
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}

fn operand(path: &str) -> CoreResult<String> {
    if path.is_empty() {
        return Err(core("empty remote path"));
    }
    quote(&if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("./{path}")
    })
}

fn attributes(record: &str) -> CoreResult<FileAttributes> {
    let fields: Vec<_> = record.split(' ').collect();
    if fields.len() != 3 {
        return Err(core("invalid remote metadata"));
    }
    let mut attrs = FileAttributes::empty();
    attrs.permissions = Some(u32::from_str_radix(fields[0], 16).map_err(core)?);
    attrs.size = Some(fields[1].parse::<u64>().map_err(core)?);
    attrs.mtime = Some(fields[2].parse::<u32>().map_err(core)?);
    Ok(attrs)
}

struct Wire {
    channel: Option<Channel<client::Msg>>,
    pending: VecDeque<u8>,
    stderr: Vec<u8>,
    status: Option<u32>,
    closed: bool,
}

impl Drop for Wire {
    fn drop(&mut self) {
        if let Some(channel) = self.channel.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                let _ = channel.close().await;
            });
        }
    }
}

impl Wire {
    async fn open(connection: &SshConnectionHandle, command: &str) -> Result<Self, TransferError> {
        let channel = tokio::time::timeout(IO_TIMEOUT, connection.open_session_channel())
            .await
            .map_err(failure)?
            .map_err(failure)?;
        let wire = Self {
            channel: Some(channel),
            pending: VecDeque::new(),
            stderr: Vec::new(),
            status: None,
            closed: false,
        };
        tokio::time::timeout(IO_TIMEOUT, wire.channel().exec(true, command))
            .await
            .map_err(failure)?
            .map_err(failure)?;
        Ok(wire)
    }

    fn channel(&self) -> &Channel<client::Msg> {
        self.channel.as_ref().expect("active SCP channel")
    }

    async fn next_data(&mut self) -> Result<Option<Vec<u8>>, TransferError> {
        if self.closed {
            return Ok(None);
        }
        let result = tokio::time::timeout(IO_TIMEOUT, async {
            loop {
                match self
                    .channel
                    .as_mut()
                    .expect("active SCP channel")
                    .wait()
                    .await
                {
                    Some(ChannelMsg::Data { data }) => return Ok(Some(data.to_vec())),
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if self.stderr.len().saturating_add(data.len()) > HEADER_LIMIT {
                            return Err(failure("remote error output exceeded the limit"));
                        }
                        self.stderr.extend_from_slice(&data);
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => self.status = Some(exit_status),
                    Some(ChannelMsg::Failure) => {
                        return Err(failure("SSH server rejected remote command"));
                    }
                    Some(ChannelMsg::ExitSignal { .. }) => {
                        return Err(failure("remote command terminated by signal"));
                    }
                    Some(ChannelMsg::Close) | None => {
                        self.closed = true;
                        return Ok(None);
                    }
                    _ => {}
                }
            }
        })
        .await;
        result.map_err(|_| failure("remote command timed out"))?
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), TransferError> {
        tokio::time::timeout(IO_TIMEOUT, self.channel().data(bytes))
            .await
            .map_err(failure)?
            .map_err(failure)
    }

    async fn read(&mut self, bytes: &mut [u8]) -> Result<(), TransferError> {
        let mut offset = 0;
        while offset < bytes.len() {
            if self.pending.is_empty() {
                let data = self.next_data().await?.ok_or_else(|| {
                    failure(format!(
                        "unexpected end of SCP data: {}",
                        String::from_utf8_lossy(&self.stderr)
                    ))
                })?;
                self.pending.extend(data);
            }
            let count = (bytes.len() - offset).min(self.pending.len());
            for target in &mut bytes[offset..offset + count] {
                *target = self.pending.pop_front().expect("buffered SCP data");
            }
            offset += count;
        }
        Ok(())
    }

    async fn line(&mut self) -> Result<Vec<u8>, TransferError> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0];
            self.read(&mut byte).await?;
            if byte[0] == b'\n' {
                return Ok(line);
            }
            if line.len() == HEADER_LIMIT {
                return Err(failure("SCP header exceeded the limit"));
            }
            line.push(byte[0]);
        }
    }

    async fn ack(&mut self) -> Result<(), TransferError> {
        let mut code = [0];
        self.read(&mut code).await?;
        match code[0] {
            0 => Ok(()),
            1 | 2 => Err(failure(
                String::from_utf8_lossy(&self.line().await?).into_owned(),
            )),
            _ => Err(failure("invalid SCP acknowledgement")),
        }
    }

    async fn finish(&mut self) -> Result<(), TransferError> {
        if !self.pending.is_empty() {
            return Err(failure("unexpected trailing SCP data"));
        }
        while let Some(data) = self.next_data().await? {
            if !data.is_empty() {
                return Err(failure("unexpected trailing SCP data"));
            }
        }
        if self.status != Some(0) {
            return Err(failure(format!(
                "remote command failed ({:?}): {}",
                self.status,
                String::from_utf8_lossy(&self.stderr)
            )));
        }
        Ok(())
    }
}

impl ScpService {
    pub(super) async fn connect(connection: &SshConnectionHandle) -> CoreResult<Self> {
        let service = Self {
            connection: connection.clone(),
        };
        let probe = service.command("command -v scp >/dev/null && stat -c '%f %s %Y' / >/dev/null && readlink -f / >/dev/null && printf pipit-scp-ready").await?;
        if probe != b"pipit-scp-ready" {
            return Err(core("SCP shell capability probe failed"));
        }
        let mut wire = Wire::open(connection, "scp -t .").await.map_err(core)?;
        wire.ack().await.map_err(core)?;
        wire.channel().eof().await.map_err(core)?;
        wire.finish().await.map_err(core)?;
        Ok(service)
    }

    async fn command(&self, command: &str) -> CoreResult<Vec<u8>> {
        tokio::time::timeout(IO_TIMEOUT, async {
            let mut wire = Wire::open(&self.connection, command).await.map_err(core)?;
            wire.channel().eof().await.map_err(core)?;
            let mut output = Vec::new();
            while let Some(data) = wire.next_data().await.map_err(core)? {
                if output.len().saturating_add(data.len()) > COMMAND_LIMIT {
                    return Err(core("remote directory output exceeded the limit"));
                }
                output.extend_from_slice(&data);
            }
            wire.finish().await.map_err(core)?;
            Ok(output)
        })
        .await
        .map_err(|_| core("remote command timed out"))?
    }

    pub(super) async fn list_dir(&self, path: &str) -> CoreResult<Vec<SftpEntry>> {
        let output = self.command(&format!(
            "dir={}; [ -d \"$dir\" ] && [ -r \"$dir\" ] && [ -x \"$dir\" ] || exit 1; for path in \"$dir\"/* \"$dir\"/.[!.]* \"$dir\"/..?*; do [ -e \"$path\" ] || [ -L \"$path\" ] || continue; attrs=$(stat -c '%f %s %Y' -- \"$path\") || exit 1; printf '%s\\0%s\\0' \"${{path##*/}}\" \"$attrs\"; done",
            operand(path)?
        )).await?;
        let records: Vec<_> = output.split(|byte| *byte == 0).collect();
        if records.last() != Some(&&b""[..]) || records.len() % 2 != 1 {
            return Err(core("invalid remote directory records"));
        }
        let mut entries = Vec::new();
        for pair in records[..records.len() - 1].chunks_exact(2) {
            let name = std::str::from_utf8(pair[0]).map_err(core)?;
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                return Err(core("invalid remote filename"));
            }
            let attrs = attributes(std::str::from_utf8(pair[1]).map_err(core)?)?;
            entries.push(SftpEntry {
                name: name.to_owned(),
                path: format!("{}/{name}", path.trim_end_matches('/')),
                is_dir: attrs
                    .permissions
                    .is_some_and(|mode| mode & 0o170000 == 0o040000),
                size: attrs.size.unwrap_or(0),
                permissions: attrs.permissions.filter(|_| !attrs.is_symlink()),
                mtime: attrs.mtime,
            });
        }
        entries.sort_by(|left, right| {
            right
                .is_dir
                .cmp(&left.is_dir)
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(entries)
    }

    pub(super) async fn stat(&self, path: &str) -> CoreResult<FileAttributes> {
        let output = self
            .command(&format!("stat -c '%f %s %Y' -- {}", operand(path)?))
            .await?;
        attributes(
            std::str::from_utf8(&output)
                .map_err(core)?
                .trim_end_matches('\n'),
        )
    }

    async fn source_stat(&self, path: &str) -> CoreResult<FileAttributes> {
        let output = self
            .command(&format!("stat -L -c '%f %s %Y' -- {}", operand(path)?))
            .await?;
        attributes(
            std::str::from_utf8(&output)
                .map_err(core)?
                .trim_end_matches('\n'),
        )
    }

    pub(super) async fn realpath(&self, path: &str) -> CoreResult<String> {
        let output = self
            .command(&format!("readlink -f -- {}", operand(path)?))
            .await?;
        let text = String::from_utf8(output).map_err(core)?;
        let path = text
            .strip_suffix('\n')
            .filter(|path| path.starts_with('/'))
            .ok_or_else(|| core("invalid canonical remote path"))?;
        Ok(path.to_owned())
    }

    pub(super) async fn create_file(&self, path: &str) -> CoreResult<()> {
        self.command(&format!("(umask 077; set -C; : > {})", operand(path)?))
            .await
            .map(|_| ())
    }

    pub(super) async fn mkdir(&self, path: &str) -> CoreResult<()> {
        self.command(&format!("mkdir -m 700 -- {}", operand(path)?))
            .await
            .map(|_| ())
    }

    pub(super) async fn rename(&self, old: &str, new: &str) -> CoreResult<()> {
        let target = operand(new)?;
        let source = operand(old)?;
        self.command(&format!("[ ! -e {target} ] && [ ! -L {target} ] && mv -nT -- {source} {target} && [ ! -e {source} ] && [ ! -L {source} ]")).await.map(|_| ())
    }

    pub(super) async fn remove_file(&self, path: &str) -> CoreResult<()> {
        self.command(&format!("rm -- {}", operand(path)?))
            .await
            .map(|_| ())
    }

    pub(super) async fn remove_dir(&self, path: &str) -> CoreResult<()> {
        self.command(&format!("rmdir -- {}", operand(path)?))
            .await
            .map(|_| ())
    }

    pub(super) async fn chmod(&self, path: &str, mode: u32) -> CoreResult<()> {
        self.command(&format!("chmod {:o} -- {}", mode & 0o777, operand(path)?))
            .await
            .map(|_| ())
    }

    async fn exists(&self, path: &str) -> Result<bool, TransferError> {
        let path = operand(path).map_err(failure)?;
        let output = self
            .command(&format!(
                "if [ -e {path} ] || [ -L {path} ]; then printf yes; else printf no; fi"
            ))
            .await
            .map_err(failure)?;
        match output.as_slice() {
            b"yes" => Ok(true),
            b"no" => Ok(false),
            _ => Err(failure("invalid existence response")),
        }
    }

    async fn receive(
        &self,
        remote: &str,
        local: &mut tokio::fs::File,
        options: &TransferCopy,
    ) -> Result<(), TransferError> {
        let attrs = self.source_stat(remote).await.map_err(failure)?;
        if attrs
            .permissions
            .is_none_or(|mode| mode & 0o170000 != 0o100000)
        {
            return Err(failure(
                "SCP download requires a regular file, not a link or special file",
            ));
        }
        let mut wire = Wire::open(
            &self.connection,
            &format!("scp -f {}", operand(remote).map_err(failure)?),
        )
        .await?;
        wire.write(&[0]).await?;
        let header = wire.line().await?;
        let size = parse_header(&header)?;
        if attrs.size != Some(size) {
            return Err(TransferError::RemoteChanged);
        }
        wire.write(&[0]).await?;
        let mut remaining = size;
        let mut buffer = vec![0; CHUNK_SIZE];
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            options
                .until_cancelled("receive SCP data", wire.read(&mut buffer[..count]))
                .await?;
            options
                .until_cancelled(
                    "write temporary download",
                    local.write_all(&buffer[..count]),
                )
                .await?;
            remaining -= count as u64;
            options.progress.fetch_add(count as u64, Ordering::Relaxed);
        }
        wire.ack().await?;
        wire.write(&[0]).await?;
        wire.channel().eof().await.map_err(failure)?;
        wire.finish().await?;
        if SftpRevision::from_attrs(&self.source_stat(remote).await.map_err(failure)?)
            != SftpRevision::from_attrs(&attrs)
        {
            return Err(TransferError::RemoteChanged);
        }
        Ok(())
    }

    pub(super) async fn download(
        &self,
        remote: &str,
        destination: &Path,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<PathBuf>, TransferError> {
        if options
            .download
            .as_ref()
            .is_some_and(|control| control.checkpoint.is_some())
        {
            return Err(TransferError::InvalidCheckpoint);
        }
        if tokio::fs::symlink_metadata(destination).await.is_ok() {
            match options.conflict {
                ConflictPolicy::Ask => return Err(TransferError::Conflict),
                ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                _ => {}
            }
        }
        let name = destination
            .file_name()
            .ok_or_else(|| failure("invalid local filename"))?;
        let part = download_part(destination, Uuid::new_v4());
        let mut open = tokio::fs::OpenOptions::new();
        open.create_new(true).write(true);
        #[cfg(unix)]
        open.mode(0o600);
        let mut file = open.open(&part).await.map_err(failure)?;
        let result = async {
            tokio::select! {
                biased;
                _ = options.cancel.cancelled() => return Err(TransferError::Cancelled),
                result = self.receive(remote, &mut file, options) => result?,
            }
            file.sync_all().await.map_err(failure)?;
            drop(file);
            commit_local(&part, destination, name, options).await
        }
        .await;
        let cleanup = tokio::fs::remove_file(&part)
            .await
            .err()
            .filter(|error| error.kind() != ErrorKind::NotFound);
        finish_cleanup(result, part.display().to_string(), cleanup)
    }

    async fn send(
        &self,
        local: &Path,
        remote: &str,
        options: &TransferCopy,
    ) -> Result<(), TransferError> {
        let metadata = upload_source_metadata(local, options).await?;
        if !metadata.is_file() {
            return Err(failure("SCP upload requires a regular file"));
        }
        let mut file = tokio::fs::File::open(local).await.map_err(failure)?;
        let mut wire = Wire::open(
            &self.connection,
            &format!("scp -t {}", operand(remote).map_err(failure)?),
        )
        .await?;
        wire.ack().await?;
        wire.write(format!("C0600 {} data\n", metadata.len()).as_bytes())
            .await?;
        wire.ack().await?;
        let mut remaining = metadata.len();
        let mut buffer = vec![0; CHUNK_SIZE];
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])
                .await
                .map_err(failure)?;
            wire.write(&buffer[..count]).await?;
            remaining -= count as u64;
            options.progress.fetch_add(count as u64, Ordering::Relaxed);
        }
        if file.read(&mut buffer[..1]).await.map_err(failure)? != 0 {
            return Err(failure("local upload source grew during transfer"));
        }
        wire.write(&[0]).await?;
        wire.ack().await?;
        wire.channel().eof().await.map_err(failure)?;
        wire.finish().await
    }

    async fn publish(
        &self,
        part: &str,
        destination: &str,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<String>, TransferError> {
        let name = destination
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| failure("invalid remote filename"))?;
        let prefix = &destination[..destination.len() - name.len()];
        for number in 0..=MAX_KEEP_BOTH_NAMES {
            options.check_cancelled()?;
            let target = if number == 0 {
                destination.to_owned()
            } else {
                format!(
                    "{prefix}{}",
                    copy_name(OsStr::new(name), number, false).to_string_lossy()
                )
            };
            let source = operand(part).map_err(failure)?;
            let quoted = operand(&target).map_err(failure)?;
            let command = if options.conflict == ConflictPolicy::Overwrite {
                format!("[ ! -d {quoted} ] && mv -fT -- {source} {quoted}")
            } else {
                format!("ln -T -- {source} {quoted}")
            };
            match self.command(&command).await {
                Ok(_) => return Ok(committed(target)),
                Err(error) => {
                    if !self.exists(&target).await? {
                        return Err(failure(error));
                    }
                    match options.conflict {
                        ConflictPolicy::KeepBoth => continue,
                        ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                        ConflictPolicy::Ask => return Err(TransferError::Conflict),
                        ConflictPolicy::Overwrite => return Err(failure(error)),
                    }
                }
            }
        }
        Err(TransferError::Conflict)
    }

    pub(super) async fn upload(
        &self,
        local: &Path,
        destination: &str,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<String>, TransferError> {
        if self.exists(destination).await? {
            match options.conflict {
                ConflictPolicy::Ask => return Err(TransferError::Conflict),
                ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                _ => {}
            }
        }
        let (parent, name) = destination.rsplit_once('/').unwrap_or((".", destination));
        if name.is_empty() || name == "." || name == ".." {
            return Err(failure("invalid remote filename"));
        }
        let staging = format!("{parent}/.pipit-{}.part", Uuid::new_v4());
        self.mkdir(&staging).await.map_err(failure)?;
        let part = format!("{staging}/data");
        let result = async {
            tokio::select! {
                biased;
                _ = options.cancel.cancelled() => return Err(TransferError::Cancelled),
                result = self.send(local, &part, options) => result?,
            }
            self.publish(&part, destination, options).await
        }
        .await;
        let cleanup = self
            .command(&format!(
                "rm -f -- {}; rmdir -- {}",
                operand(&part).map_err(failure)?,
                operand(&staging).map_err(failure)?
            ))
            .await
            .err();
        finish_cleanup(result, staging, cleanup)
    }

    pub(super) async fn read_text(&self, remote: &str) -> Result<RemoteText, TransferError> {
        let attrs = self.stat(remote).await.map_err(failure)?;
        if attrs
            .permissions
            .is_none_or(|mode| mode & 0o170000 != 0o100000)
        {
            return Err(failure("editing requires a regular file"));
        }
        let revision = SftpRevision::from_attrs(&attrs)
            .ok_or_else(|| failure("editing requires a regular file"))?;
        if revision.length > MAX_EDIT_BYTES {
            return Err(failure("the file exceeds the 4 MiB editing limit"));
        }
        let directory = tempfile::tempdir().map_err(failure)?;
        let local = directory.path().join("text");
        self.download(
            remote,
            &local,
            &TransferCopy::new(
                Arc::new(AtomicU64::new(0)),
                CancellationToken::new(),
                ConflictPolicy::Ask,
            ),
        )
        .await?;
        if SftpRevision::from_attrs(&self.stat(remote).await.map_err(failure)?) != Some(revision) {
            return Err(TransferError::RemoteChanged);
        }
        let mut bytes = Vec::new();
        tokio::fs::File::open(local)
            .await
            .map_err(failure)?
            .take(MAX_EDIT_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(failure)?;
        if bytes.len() as u64 > MAX_EDIT_BYTES || bytes.contains(&0) {
            return Err(failure("remote text must be non-binary UTF-8 under 4 MiB"));
        }
        let text = String::from_utf8(bytes).map_err(failure)?;
        Ok(RemoteText { text, revision })
    }

    pub(super) async fn download_directory(
        &self,
        remote: &str,
        destination: &Path,
        options: &TransferCopy,
        total: &AtomicU64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        if tokio::fs::symlink_metadata(destination).await.is_ok() {
            match options.conflict {
                ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                ConflictPolicy::Ask => return Err(TransferError::Conflict),
                _ => {}
            }
        }
        let parent = destination
            .parent()
            .ok_or_else(|| failure("invalid local folder"))?;
        let name = destination
            .file_name()
            .ok_or_else(|| failure("invalid local folder name"))?;
        let staging = tempfile::Builder::new()
            .prefix(".pipit-")
            .suffix(".part")
            .tempdir_in(parent)
            .map_err(failure)?;
        let mut pending = vec![(remote.to_owned(), staging.path().to_owned())];
        let mut files = Vec::new();
        let mut size = 0u64;
        while let Some((source, target)) = pending.pop() {
            options.check_cancelled()?;
            if self
                .stat(&source)
                .await
                .map_err(failure)?
                .permissions
                .is_none_or(|mode| mode & 0o170000 != 0o040000)
            {
                return Err(failure("folder download cannot follow links"));
            }
            for entry in self.list_dir(&source).await.map_err(failure)? {
                let component = safe_download_name(&entry.name)
                    .ok_or_else(|| failure("invalid remote filename"))?;
                let local = target.join(component);
                if entry.is_dir {
                    tokio::fs::create_dir(&local).await.map_err(failure)?;
                    pending.push((entry.path, local));
                } else if entry
                    .permissions
                    .is_some_and(|mode| mode & 0o170000 == 0o100000)
                {
                    size = size.saturating_add(entry.size);
                    files.push((entry.path, local));
                } else {
                    return Err(failure(
                        "folder download cannot include links or special files",
                    ));
                }
            }
        }
        total.store(size, Ordering::Relaxed);
        let mut nested = options.clone();
        nested.download = None;
        nested.conflict = ConflictPolicy::Ask;
        for (source, target) in files {
            self.download(&source, &target, &nested).await?;
        }
        for number in 0..=MAX_KEEP_BOTH_NAMES {
            options.check_cancelled()?;
            let target = if number == 0 {
                destination.to_owned()
            } else {
                destination.with_file_name(copy_name(name, number, true))
            };
            match rename_directory_exclusive(staging.path(), &target) {
                Ok(()) => {
                    let _ = staging.keep();
                    return Ok(committed(target.display().to_string()));
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => match options.conflict {
                    ConflictPolicy::KeepBoth => continue,
                    ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                    ConflictPolicy::Overwrite => {
                        if !tokio::fs::symlink_metadata(&target)
                            .await
                            .is_ok_and(|metadata| metadata.is_dir())
                        {
                            return Err(failure("cannot replace a non-directory with a folder"));
                        }
                        return replace_local_directory(staging, &target);
                    }
                    ConflictPolicy::Ask => return Err(TransferError::Conflict),
                },
                Err(error) => return Err(failure(error)),
            }
        }
        Err(TransferError::Conflict)
    }

    pub(super) async fn upload_directory(
        &self,
        local: &Path,
        destination: &str,
        options: &TransferCopy,
        total: &AtomicU64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        if self.exists(destination).await? && options.conflict == ConflictPolicy::Skip {
            return Ok(TransferOutcome::Skipped);
        }
        let (entries, size) = collect_upload_directory(local, options).await?;
        total.store(size, Ordering::Relaxed);
        if options.conflict == ConflictPolicy::Ask && self.exists(destination).await? {
            return Err(TransferError::Conflict);
        }
        if options.conflict == ConflictPolicy::Overwrite && self.exists(destination).await? {
            return Err(TransferError::Unsupported(
                "atomic replacement of existing folders over SCP",
            ));
        }
        let (parent, name) = destination.rsplit_once('/').unwrap_or((".", destination));
        if name.is_empty() || name == "." || name == ".." {
            return Err(failure("invalid remote folder name"));
        }
        let staging = format!("{parent}/.pipit-{}.part", Uuid::new_v4());
        self.mkdir(&staging).await.map_err(failure)?;
        let mut created = Vec::new();
        let mut nested = options.clone();
        nested.conflict = ConflictPolicy::Ask;
        let result = async {
            for entry in entries {
                options.check_cancelled()?;
                let path = format!("{staging}/{}", entry.relative);
                if entry.directory {
                    self.mkdir(&path).await.map_err(failure)?;
                } else {
                    self.upload(&entry.local, &path, &nested).await?;
                }
                created.push((path, entry.directory));
            }
            for number in 0..=MAX_KEEP_BOTH_NAMES {
                options.check_cancelled()?;
                let target = if number == 0 {
                    destination.to_owned()
                } else {
                    format!(
                        "{parent}/{}",
                        copy_name(OsStr::new(name), number, true).to_string_lossy()
                    )
                };
                self.command(&format!(
                    "mv -nT -- {} {}",
                    operand(&staging).map_err(failure)?,
                    operand(&target).map_err(failure)?
                ))
                .await
                .map_err(failure)?;
                if !self.exists(&staging).await? {
                    return Ok(committed(target));
                }
                match options.conflict {
                    ConflictPolicy::KeepBoth => continue,
                    ConflictPolicy::Skip => return Ok(TransferOutcome::Skipped),
                    ConflictPolicy::Overwrite => {
                        return Err(TransferError::Unsupported(
                            "atomic replacement of existing folders over SCP",
                        ));
                    }
                    ConflictPolicy::Ask => return Err(TransferError::Conflict),
                }
            }
            Err(TransferError::Conflict)
        }
        .await;
        if matches!(result, Ok(TransferOutcome::Committed { .. })) {
            return result;
        }
        let mut cleanup = None;
        for (path, directory) in created.into_iter().rev() {
            let removed = if directory {
                self.remove_dir(&path).await
            } else {
                self.remove_file(&path).await
            };
            if let Err(error) = removed {
                cleanup = Some(error);
            }
        }
        if let Err(error) = self.remove_dir(&staging).await {
            cleanup = Some(error);
        }
        finish_cleanup(result, staging, cleanup)
    }
}

fn parse_header(header: &[u8]) -> Result<u64, TransferError> {
    if matches!(header.first(), Some(1 | 2)) {
        return Err(failure(String::from_utf8_lossy(&header[1..])));
    }
    let text = std::str::from_utf8(header).map_err(failure)?;
    let mut fields = text.splitn(3, ' ');
    let mode = fields.next().unwrap_or_default();
    let size = fields
        .next()
        .ok_or_else(|| failure("invalid SCP file header"))?;
    let name = fields
        .next()
        .ok_or_else(|| failure("invalid SCP filename"))?;
    if mode.len() != 5
        || !mode.starts_with('C')
        || !mode[1..].bytes().all(|byte| matches!(byte, b'0'..=b'7'))
        || size.is_empty()
        || !size.bytes().all(|byte| byte.is_ascii_digit())
        || name.is_empty()
        || safe_download_name(name).is_none()
        || name.contains(['\r', '\n'])
    {
        return Err(failure("unsafe or invalid SCP file header"));
    }
    size.parse().map_err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scp_headers_are_bounded_to_single_regular_file() {
        assert_eq!(parse_header(b"C0644 12 file name.txt").unwrap(), 12);
        for header in [
            b"D0755 0 folder".as_slice(),
            b"C0644 5 ../evil",
            b"C0644 5 /tmp/evil",
            b"C0644 -1 file",
            b"C0644 18446744073709551616 file",
            b"C0999 5 file",
            b"C0644 1 ",
            b"C0644 1 a\nb",
        ] {
            assert!(parse_header(header).is_err());
        }
    }

    #[test]
    fn scp_paths_are_shell_quoted_and_never_options() {
        assert_eq!(
            operand("-odd 'name;$(id)").unwrap(),
            "'./-odd '\"'\"'name;$(id)'"
        );
        assert!(operand("a\0b").is_err());
        assert!(operand("").is_err());
        assert_eq!(attributes("81a4 708 1700000000").unwrap().size, Some(708));
        assert!(attributes("81a4 bad 0").is_err());
    }
}
