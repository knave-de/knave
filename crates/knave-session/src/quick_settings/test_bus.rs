//! A private system-type D-Bus daemon for tests of system service clients.
use std::{io::BufRead, time::Duration};
use zbus::Connection;

pub(super) struct PrivateBus {
    child: std::process::Child,
    pub(super) address: String,
    _directory: tempfile::TempDir,
}
impl PrivateBus {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("system-bus.conf");
        std::fs::write(&config, "<busconfig><type>system</type><listen>unix:tmpdir=/tmp</listen><policy context=\"default\"><allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>").unwrap();
        let mut child = std::process::Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon test dependency");
        let mut address = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            child,
            address: address.trim().into(),
            _directory: dir,
        }
    }
    pub(super) async fn connect(&self) -> Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .unwrap()
            .method_timeout(Duration::from_secs(3))
            .build()
            .await
            .unwrap()
    }
}
impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
