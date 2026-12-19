//! Only a direct session participates in host sleep coordination.
use super::{DesktopCommand, desktop};
use futures_util::StreamExt;
use std::time::Duration;
use zbus::{
    Proxy,
    zvariant::{OwnedFd, OwnedObjectPath},
};

pub(super) async fn monitor() {
    let mut delay = 1;
    loop {
        if let Err(error) = listen().await {
            eprintln!("knave-session: logind lock listener: {error}");
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(60);
    }
}

async fn inhibit(manager: &Proxy<'_>) -> zbus::Result<OwnedFd> {
    manager
        .call(
            "Inhibit",
            &("sleep", "Knave", "Lock all displays before sleep", "delay"),
        )
        .await
}

async fn listen() -> zbus::Result<()> {
    let connection = zbus::connection::Builder::system()?
        .method_timeout(Duration::from_secs(3))
        .build()
        .await?;
    listen_on(&connection, || desktop(DesktopCommand::Lock)).await
}

async fn listen_on<F: Future<Output = Result<(), String>>>(
    connection: &zbus::Connection,
    lock: impl Fn() -> F,
) -> zbus::Result<()> {
    let manager = Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let path: OwnedObjectPath = manager
        .call("GetSessionByPID", &(std::process::id(),))
        .await?;
    let session = Proxy::new(
        connection,
        "org.freedesktop.login1",
        path,
        "org.freedesktop.login1.Session",
    )
    .await?;
    let mut locks = session.receive_signal("Lock").await?;
    let mut sleep = manager.receive_signal("PrepareForSleep").await?;
    let mut inhibitor = Some(inhibit(&manager).await?);
    loop {
        let preparing = tokio::select! {
            event=locks.next()=>{if event.is_none(){break} false}
            event=sleep.next()=>{
                let Some(event)=event else{break};
                if !event.body().deserialize::<bool>()? {
                    eprintln!("knave-session: resumed from sleep");
                    if inhibitor.is_none(){inhibitor=Some(inhibit(&manager).await?);}
                    continue
                }
                true
            }
        };
        if preparing {
            eprintln!("knave-session: locking the desktop before sleep");
        }
        match lock().await {
            Ok(()) if preparing => eprintln!("knave-session: desktop locked; allowing sleep"),
            Ok(()) => {}
            Err(error) => eprintln!("knave-session: lock failed: {error}"),
        }
        // Release the delay even when locking failed: a desktop on an inactive
        // VT cannot present its lock frame, and holding on only makes logind
        // wait out its timeout before every suspend.
        if preparing {
            drop(inhibitor.take());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::test_bus::PrivateBus;
    use super::*;
    use std::{
        io::Read,
        os::unix::net::UnixStream,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use zbus::object_server::SignalEmitter;

    const SESSION: &str = "/org/freedesktop/login1/session/_31";

    #[derive(Clone, Default)]
    struct FakeLogind {
        inhibits: Arc<AtomicUsize>,
        held: Arc<Mutex<Vec<UnixStream>>>,
    }
    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl FakeLogind {
        #[zbus(name = "GetSessionByPID")]
        async fn get_session_by_pid(&self, _pid: u32) -> OwnedObjectPath {
            SESSION.try_into().unwrap()
        }
        async fn inhibit(&self, what: &str, _who: &str, _why: &str, mode: &str) -> OwnedFd {
            assert_eq!((what, mode), ("sleep", "delay"));
            let (ours, theirs) = UnixStream::pair().unwrap();
            self.held.lock().unwrap().push(ours);
            self.inhibits.fetch_add(1, Ordering::SeqCst);
            std::os::fd::OwnedFd::from(theirs).into()
        }
        #[zbus(signal)]
        async fn prepare_for_sleep(emitter: &SignalEmitter<'_>, start: bool) -> zbus::Result<()>;
    }
    struct FakeSession;
    #[zbus::interface(name = "org.freedesktop.login1.Session")]
    impl FakeSession {
        #[zbus(signal)]
        async fn lock(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    }

    async fn eventually(what: &str, condition: impl Fn() -> bool) {
        for _ in 0..300 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[test]
    fn locks_before_sleep_and_inhibits_again_after_resume() {
        sleep_cycle(Ok(()));
    }

    #[test]
    fn releases_the_sleep_delay_when_locking_fails() {
        // An inactive VT's compositor cannot present the lock frame.
        sleep_cycle(Err("session lock not confirmed".into()));
    }

    fn sleep_cycle(outcome: Result<(), String>) {
        let bus = PrivateBus::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let logind = FakeLogind::default();
            let server = bus.connect().await;
            let objects = server.object_server();
            objects
                .at("/org/freedesktop/login1", logind.clone())
                .await
                .unwrap();
            objects.at(SESSION, FakeSession).await.unwrap();
            server.request_name("org.freedesktop.login1").await.unwrap();
            let client = bus.connect().await;
            let requests = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&requests);
            let listener = tokio::spawn(async move {
                listen_on(&client, || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    std::future::ready(outcome.clone())
                })
                .await
            });
            let inhibits = || logind.inhibits.load(Ordering::SeqCst);
            eventually("the first sleep delay lock", || inhibits() == 1).await;

            let emitter = SignalEmitter::new(&server, "/org/freedesktop/login1").unwrap();
            FakeLogind::prepare_for_sleep(&emitter, true).await.unwrap();
            eventually("a lock request", || requests.load(Ordering::SeqCst) == 1).await;
            let mut held = logind.held.lock().unwrap().remove(0);
            held.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            // A blocking read here would stall the listener on this runtime.
            let released = tokio::task::spawn_blocking(move || held.read(&mut [0; 1]))
                .await
                .unwrap();
            assert_eq!(
                released.unwrap(),
                0,
                "the sleep delay lock was not released"
            );

            FakeLogind::prepare_for_sleep(&emitter, false)
                .await
                .unwrap();
            eventually("the sleep delay lock after resume", || inhibits() == 2).await;
            assert_eq!(requests.load(Ordering::SeqCst), 1);
            listener.abort();
        });
    }
}
