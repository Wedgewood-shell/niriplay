//! niri sees the XWayland bridge as the Wayland client, not the game process.
use std::{
    env,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        res::{ClientIdMask, ClientIdSpec, ConnectionExt as _},
        xproto::{Atom, AtomEnum, ConnectionExt as _, MapState, Window as Xid},
    },
    rust_connection::RustConnection,
};

type Result<T> = anyhow::Result<T>;

struct Client {
    xid: Xid,
    class: Vec<String>,
    title: Option<String>,
    pid: Option<u32>,
}

#[derive(Default)]
pub struct Lookup {
    last_scan: Option<Instant>,
    display: Option<Display>,
    clients: Vec<Client>,
}

impl Lookup {
    pub fn pid_for(&mut self, app_id: Option<&str>, title: Option<&str>) -> Option<u32> {
        env::var_os("DISPLAY").filter(|s| !s.is_empty())?;
        if self
            .last_scan
            .is_none_or(|scanned| scanned.elapsed() >= Duration::from_millis(120))
        {
            self.last_scan = Some(Instant::now());
            if self.display.is_none() {
                self.display = Display::open().ok();
            }
            match self.display.as_ref().map(Display::clients).transpose() {
                Ok(clients) => self.clients = clients.unwrap_or_default(),
                Err(_) => {
                    self.display = None;
                    self.clients.clear();
                }
            }
        }
        unique_pid(&self.clients, app_id, title)
    }
}

fn unique_pid(clients: &[Client], app_id: Option<&str>, title: Option<&str>) -> Option<u32> {
    let app_id = app_id.filter(|s| !s.is_empty());
    let title = title.filter(|s| !s.is_empty());
    if app_id.is_none() && title.is_none() {
        return None;
    }
    let mut matches = clients.iter().filter(|client| {
        app_id.is_none_or(|id| {
            client
                .class
                .iter()
                .any(|class| class.eq_ignore_ascii_case(id))
        }) && title.is_none_or(|title| client.title.as_deref() == Some(title))
    });
    let pid = matches.next()?.pid?;
    // Multiple windows from a single X11 client are fine; do not guess if
    // another process has a window with an identical class and title.
    matches.all(|client| client.pid == Some(pid)).then_some(pid)
}

struct Display {
    conn: RustConnection,
    root: Xid,
    net_pid: Atom,
    net_name: Atom,
    xres: bool,
}

impl Display {
    fn open() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let net_pid = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
        let net_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
        let xres = conn
            .res_query_version(1, 2)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|v| (v.server_major, v.server_minor) >= (1, 2));
        Ok(Self {
            conn,
            root,
            net_pid,
            net_name,
            xres,
        })
    }

    fn clients(&self) -> Result<Vec<Client>> {
        let mut clients = Vec::new();
        for xid in self.conn.query_tree(self.root)?.reply()?.children {
            if let Some(client) = self.client(xid) {
                clients.push(client);
            } else if let Ok(tree) = self.conn.query_tree(xid)?.reply() {
                // Some X11 window managers reparent the client into a frame.
                clients.extend(
                    tree.children
                        .into_iter()
                        .filter_map(|child| self.client(child)),
                );
            }
        }
        for client in &mut clients {
            client.pid = self.pid(client.xid);
        }
        Ok(clients)
    }

    fn client(&self, xid: Xid) -> Option<Client> {
        let attrs = self.conn.get_window_attributes(xid).ok()?.reply().ok()?;
        if attrs.map_state != MapState::VIEWABLE || attrs.override_redirect {
            return None;
        }
        let class: Vec<_> = self
            .property(xid, AtomEnum::WM_CLASS.into())
            .unwrap_or_default()
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(decode)
            .collect();
        let title = self
            .property(xid, self.net_name)
            .or_else(|| self.property(xid, AtomEnum::WM_NAME.into()))
            .map(|value| decode(&value));
        if class.is_empty() && title.is_none() {
            return None;
        }
        Some(Client {
            xid,
            class,
            title,
            pid: None,
        })
    }

    fn property(&self, xid: Xid, atom: Atom) -> Option<Vec<u8>> {
        let reply = self
            .conn
            .get_property(false, xid, atom, AtomEnum::ANY, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        (reply.format == 8 && !reply.value.is_empty()).then_some(reply.value)
    }

    fn pid(&self, xid: Xid) -> Option<u32> {
        if self.xres {
            let specs = [ClientIdSpec {
                client: xid,
                mask: ClientIdMask::LOCAL_CLIENT_PID,
            }];
            if let Some(pid) = self
                .conn
                .res_query_client_ids(&specs)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.ids.into_iter().find_map(|id| id.value.first().copied()))
                .filter(|p| *p > 1 && *p != u32::MAX)
            {
                return Some(pid);
            }
        }
        let reply = self
            .conn
            .get_property(false, xid, self.net_pid, AtomEnum::CARDINAL, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        reply.value32()?.next().filter(|p| *p > 1 && *p != u32::MAX)
    }
}

fn decode(value: &[u8]) -> String {
    std::str::from_utf8(value).map_or_else(
        |_| value.iter().copied().map(char::from).collect(),
        str::to_owned,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correlates_by_class_and_title_without_claiming_ambiguous_windows() {
        let client = |xid, class: &str, title: &str, pid| Client {
            xid,
            class: vec![class.to_owned()],
            title: Some(title.to_owned()),
            pid: Some(pid),
        };
        let mut clients = vec![
            client(1, "Game.exe", "Ready", 88),
            client(2, "Game.exe", "Updating", 99),
        ];
        assert_eq!(
            unique_pid(&clients, Some("game.exe"), Some("Ready")),
            Some(88)
        );
        assert_eq!(unique_pid(&clients, Some("game.exe"), None), None);
        clients.push(client(3, "Game.exe", "Ready", 100));
        assert_eq!(unique_pid(&clients, Some("game.exe"), Some("Ready")), None);
        assert_eq!(unique_pid(&clients, None, None), None);
    }
}
