//! One session-bus item per share. The portal closes the session on control exit.
use std::{collections::HashMap, sync::Arc, time::Duration};

use futures_lite::StreamExt;
use knave_portal_api::{Request, SourceKind};
use tokio::sync::Notify;
use zbus::{
    Proxy,
    object_server::ResponseDispatchNotifier,
    zvariant::{ObjectPath, OwnedValue, Value},
};

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/Menu";
const STOP: i32 = 1;
type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

struct Indicator;

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Indicator {
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "Screen sharing"
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU)
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let mut pixels = Vec::with_capacity(22 * 22 * 4);
        for y in 0..22 {
            for x in 0..22 {
                let color = if (3..19).contains(&x) && (5..16).contains(&y) {
                    if (5..17).contains(&x) && (7..14).contains(&y) {
                        [255, 197, 34, 54]
                    } else {
                        [255, 255, 255, 255]
                    }
                } else if (7..15).contains(&x) && y == 17 {
                    [255, 255, 255, 255]
                } else if (1..21).contains(&x) && (2..20).contains(&y) {
                    [255, 197, 34, 54]
                } else {
                    [0; 4]
                };
                pixels.extend(color);
            }
        }
        vec![(22, 22, pixels)]
    }
}

struct Menu {
    request: Request,
    stop: Option<Arc<Notify>>,
}

fn label(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(72)
        .collect::<String>()
        .replace('_', "__")
}

fn row(id: i32, label: String) -> zbus::fdo::Result<OwnedValue> {
    let mut properties = HashMap::<String, OwnedValue>::new();
    if id != STOP {
        properties.insert(
            "type".into(),
            Value::from("x-knave-label")
                .try_into()
                .map_err(zbus::Error::from)?,
        );
    }
    properties.insert("enabled".into(), (id == STOP).into());
    properties.insert(
        "label".into(),
        Value::from(label).try_into().map_err(zbus::Error::from)?,
    );
    Ok(Value::from((id, properties, Vec::<OwnedValue>::new()))
        .try_into()
        .map_err(zbus::Error::from)?)
}

impl Menu {
    fn rows(&self, active: Option<u32>) -> zbus::fdo::Result<Vec<OwnedValue>> {
        let app = label(&self.request.app_id);
        let mut rows = vec![
            row(STOP, "Stop sharing".into())?,
            row(
                2,
                if app.is_empty() {
                    "Screen sharing".into()
                } else {
                    format!("Sharing · {app}")
                },
            )?,
        ];
        let workspaces = self
            .request
            .sources
            .iter()
            .filter_map(|source| match source.kind {
                SourceKind::Workspace { workspace } => Some(workspace),
                _ => None,
            })
            .collect::<Vec<_>>();
        if !workspaces.is_empty() && active.is_some_and(|n| !workspaces.contains(&n)) {
            rows.push(row(100, "Frozen on this workspace".into())?);
        }
        for (id, source) in (3..).zip(&self.request.sources) {
            let name = label(&source.name);
            rows.push(row(
                id,
                match source.kind {
                    SourceKind::Monitor => format!("Screen · {name}"),
                    SourceKind::Window => format!("Window · {name}"),
                    SourceKind::Workspace { workspace } => format!("Workspace {workspace}"),
                },
            )?);
        }
        Ok(rows)
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    async fn get_layout(
        &mut self,
        id: i32,
        _depth: i32,
        _properties: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        let active = if self
            .request
            .sources
            .iter()
            .any(|s| matches!(s.kind, SourceKind::Workspace { .. }))
        {
            tokio::task::spawn_blocking(active_workspace)
                .await
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        } else {
            None
        };
        Ok((1, (id, HashMap::new(), self.rows(active)?)))
    }

    fn event(
        &mut self,
        id: i32,
        event: &str,
        _data: Value<'_>,
        _time: u32,
    ) -> ResponseDispatchNotifier<()> {
        let (reply, dispatched) = ResponseDispatchNotifier::new(());
        if id == STOP
            && event == "clicked"
            && let Some(stop) = self.stop.take()
        {
            tokio::spawn(async move {
                dispatched.await;
                stop.notify_one();
            });
        }
        reply
    }
}

fn active_workspace() -> Option<u32> {
    use knave_desktop_api::{DesktopClient, DesktopQuery, DesktopRequest, DesktopResponse};
    let response = DesktopClient::connect()
        .and_then(|mut client| client.request(&DesktopRequest::Query(DesktopQuery::Workspaces)));
    match response {
        Ok(DesktopResponse::Workspaces(workspaces)) => workspaces
            .into_iter()
            .find(|w| w.active)
            .map(|w| w.workspace.0),
        other => {
            eprintln!("knave-shell: cannot determine shared workspace state: {other:?}");
            None
        }
    }
}

async fn serve(request: Request) -> zbus::Result<()> {
    let stop = Arc::new(Notify::new());
    let connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(3))
        .serve_at(ITEM, Indicator)?
        .serve_at(
            MENU,
            Menu {
                request,
                stop: Some(stop.clone()),
            },
        )?
        .build()
        .await?;
    let watcher = Proxy::new(
        &connection,
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
    )
    .await?;
    let mut owners = watcher.receive_owner_changed().await?;
    watcher
        .call::<_, _, ()>("RegisterStatusNotifierItem", &(ITEM,))
        .await?;
    tokio::select! {
        _ = stop.notified() => Ok(()),
        _ = owners.next() => Err(zbus::Error::Failure("sharing indicator lost its tray host".into())),
    }
}

pub(super) fn run(request: Request) -> Result<(), String> {
    request.validate()?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(serve(request))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace_menu() -> Menu {
        let mut request = super::super::tests::request();
        request.operation = knave_portal_api::Operation::Sharing;
        request.sources[0].kind = SourceKind::Workspace { workspace: 2 };
        Menu {
            request,
            stop: Some(Arc::new(Notify::new())),
        }
    }

    #[test]
    fn workspace_menu_marks_only_excluded_workspaces_frozen() {
        let menu = workspace_menu();
        assert_eq!(menu.rows(Some(2)).unwrap().len(), 3);
        assert_eq!(menu.rows(None).unwrap().len(), 3);
        let rows = menu.rows(Some(1)).unwrap();
        assert_eq!(rows.len(), 4);
        for row in rows {
            let (id, fields, _): Layout = row.try_into().unwrap();
            assert_eq!(bool::try_from(&fields["enabled"]).unwrap(), id == STOP);
        }
    }

    #[tokio::test]
    async fn only_stop_click_ends_the_control_after_reply() {
        let mut menu = workspace_menu();
        let stop = menu.stop.clone().unwrap();
        drop(menu.event(2, "clicked", Value::from(0), 0));
        drop(menu.event(STOP, "hovered", Value::from(0), 0));
        assert!(menu.stop.is_some());
        let reply = menu.event(STOP, "clicked", Value::from(0), 0);
        assert!(menu.stop.is_none());
        drop(reply);
        tokio::time::timeout(Duration::from_secs(1), stop.notified())
            .await
            .unwrap();
    }
}
