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
    let manager = Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let path: OwnedObjectPath = manager
        .call("GetSessionByPID", &(std::process::id(),))
        .await?;
    let session = Proxy::new(
        &connection,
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
                    if inhibitor.is_none(){inhibitor=Some(inhibit(&manager).await?);}
                    continue
                }
                true
            }
        };
        match desktop(DesktopCommand::Lock).await {
            Ok(()) if preparing => drop(inhibitor.take()),
            Ok(()) => {}
            Err(error) => eprintln!("knave-session: lock failed: {error}"),
        }
    }
    Ok(())
}
