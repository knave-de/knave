//! Session-wide event sources for the two always-visible bar indicators.
use super::{Connection, Service, system};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
};

#[derive(Clone, Copy)]
pub(super) enum Source {
    Network,
    Audio,
}

impl Source {
    fn relevant(self, line: &[u8]) -> bool {
        matches!(self, Self::Network)
            || [b" on sink #".as_slice(), b" on server #", b" on card #"]
                .iter()
                .any(|kind| line.windows(kind.len()).any(|w| w == *kind))
    }

    async fn update(self, service: &Service, connection: &Connection) {
        // Don't hold the action permit during external reads. Discard a stale result
        // if the panel refreshed the same field while the query was running.
        // Keep sampling events while open: Close can cancel the next panel refresh.
        macro_rules! sample {
            ($field:ident, $query:expr) => {{
                let previous = {
                    let model = service.model.lock().await;
                    model.snapshot.$field.clone()
                };
                let next = $query.await.ok();
                if previous == next {
                    return;
                }
                let mut model = service.model.lock().await;
                if model.snapshot.$field != previous {
                    return;
                }
                model.snapshot.$field = next;
            }};
        }
        match self {
            Self::Network => sample!(network, system::network()),
            Self::Audio => sample!(output, system::volume(false)),
        }
        if let Err(error) = service.changed(connection).await {
            eprintln!("quick settings: status notification failed: {error}");
        }
    }

    pub(super) async fn listen(self, service: &Service, connection: &Connection) {
        let (program, arg) = match self {
            Self::Network => ("nmcli", "monitor"),
            Self::Audio => ("pactl", "subscribe"),
        };
        let mut backoff = 1;
        loop {
            let child = Command::new(program)
                .arg(arg)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn();
            self.update(service, connection).await;
            let mut child = match child {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    eprintln!("quick settings: {program} event monitoring unavailable: {e}");
                    return;
                }
                Err(e) => {
                    eprintln!("quick settings: cannot start {program}: {e}");
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    continue;
                }
            };
            let Some(stdout) = child.stdout.take() else {
                return;
            };
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match (&mut reader).take(4096).read_until(b'\n', &mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) if !self.relevant(&line) => continue,
                    Ok(_) => {}
                }
                backoff = 1;
                // Collapse bursts into one read, without accumulating a job queue.
                tokio::time::sleep(Duration::from_millis(150)).await;
                let buffered = reader.buffer().len();
                reader.consume(buffered);
                self.update(service, connection).await;
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(60);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignore_client_and_stream_churn() {
        assert!(Source::Audio.relevant(b"Event 'change' on sink #42"));
        assert!(Source::Audio.relevant(b"Event 'change' on server #4294967295"));
        assert!(!Source::Audio.relevant(b"Event 'new' on client #2"));
        assert!(!Source::Audio.relevant(b"Event 'change' on sink-input #11"));
    }
}
