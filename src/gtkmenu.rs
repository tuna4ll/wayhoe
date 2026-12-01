//! Global menu for GTK 3 apps: we offer gtk_shell1 with the "global menu bar"
//! capability, GTK then hides its in-window menu bar and tells us where its
//! org.gtk.Menus model lives; clicks go back through org.gtk.Actions.
//! shortcut: every item shows as enabled (no org.gtk.Actions state); GTK 4
//! apps keep their own menus because GTK 4 has no such export.
use smithay::reexports::wayland_server::{protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock},
};
use zbus::zvariant::OwnedValue;

#[allow(non_upper_case_globals, non_camel_case_types, unused, clippy::all)]
pub mod protocol {
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("resources/protocols/gtk-shell.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("resources/protocols/gtk-shell.xml");
}

use crate::{
    appmenu::{Address, Node},
    Wayhoe,
};
use protocol::{gtk_shell1::GtkShell1, gtk_surface1::GtkSurface1};

const GLOBAL_MENU_BAR: u32 = 2;

/// What a GTK menu item does: (object path, action name without prefix, target)
type Activation = (String, String, Option<OwnedValue>);

fn actions() -> &'static Mutex<HashMap<(Address, i32), Activation>> {
    static A: OnceLock<Mutex<HashMap<(Address, i32), Activation>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Wayhoe, GtkShell1, _>(1, ());
}

impl GlobalDispatch<GtkShell1, ()> for Wayhoe {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<GtkShell1>, _: &(), data_init: &mut DataInit<'_, Self>) {
        let shell = data_init.init(resource, ());
        shell.capabilities(GLOBAL_MENU_BAR);
    }
}

impl Dispatch<GtkShell1, ()> for Wayhoe {
    fn request(_: &mut Self, _: &Client, _: &GtkShell1, request: protocol::gtk_shell1::Request, _: &(), _: &DisplayHandle, data_init: &mut DataInit<'_, Self>) {
        if let protocol::gtk_shell1::Request::GetGtkSurface { gtk_surface, surface } = request {
            data_init.init(gtk_surface, surface);
        }
    }
}

impl Dispatch<GtkSurface1, WlSurface> for Wayhoe {
    fn request(state: &mut Self, _: &Client, _: &GtkSurface1, request: protocol::gtk_surface1::Request, surface: &WlSurface, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        if let protocol::gtk_surface1::Request::SetDbusProperties { menubar_path: Some(menubar), window_object_path, application_object_path, unique_bus_name: Some(bus), .. } = request {
            tracing::debug!("GTK menu bar for {:?}: {bus} {menubar}", surface.id());
            let addr: Address = (format!("gtk:{bus}"), menubar);
            state.appmenus.by_surface.insert(surface.id(), addr.clone());
            fetch(state.appmenus.layouts.clone(), addr, bus, application_object_path.unwrap_or_default(), window_object_path.unwrap_or_default());
        }
    }
}

/// "<Primary><Shift>s" -> "⌃⇧S"
pub fn accel_text(a: &str) -> String {
    let mut out = String::new();
    let mut rest = a;
    while let Some(r) = rest.strip_prefix('<') {
        let Some((m, after)) = r.split_once('>') else { break };
        out.push_str(match m {
            "Primary" | "Control" | "Ctrl" => "⌃",
            "Shift" => "⇧",
            "Alt" | "Mod1" => "⌥",
            "Super" | "Meta" => "⌘",
            _ => "",
        });
        rest = after;
    }
    out + &rest.to_uppercase()
}

type Item = HashMap<String, OwnedValue>;
type Menus = HashMap<(u32, u32), Vec<Item>>;

fn str_of(i: &Item, k: &str) -> Option<String> {
    i.get(k).and_then(|v| String::try_from(v.try_clone().ok()?).ok())
}

fn link(i: &Item, k: &str) -> Option<(u32, u32)> {
    <(u32, u32)>::try_from(i.get(k)?.try_clone().ok()?).ok()
}

/// Builds our tree from the org.gtk.Menus groups; sections become separators.
pub fn build(menus: &Menus, at: (u32, u32), next_id: &mut i32, acts: &mut Vec<(i32, String, Option<OwnedValue>)>, depth: usize) -> Vec<Node> {
    let mut out = vec![];
    if depth > 8 {
        return out;
    }
    for item in menus.get(&at).into_iter().flatten() {
        if let Some(sec) = link(item, ":section") {
            let inner = build(menus, sec, next_id, acts, depth + 1);
            if !inner.is_empty() {
                if !out.is_empty() {
                    out.push(Node { separator: true, enabled: true, ..Default::default() });
                }
                out.extend(inner);
            }
            continue;
        }
        *next_id += 1;
        let id = *next_id;
        let label = crate::appmenu::clean_label(&str_of(item, "label").unwrap_or_default());
        let children = link(item, ":submenu").map(|sub| build(menus, sub, next_id, acts, depth + 1)).unwrap_or_default();
        if let Some(a) = str_of(item, "action") {
            acts.push((id, a, item.get("target").and_then(|v| v.try_clone().ok())));
        }
        out.push(Node {
            id,
            label,
            enabled: true,
            separator: false,
            shortcut: str_of(item, "accel").map(|a| accel_text(&a)).unwrap_or_default(),
            toggle: None,
            submenu: !children.is_empty(),
            children,
        });
    }
    out
}

fn load(bus: &str, path: &str) -> Option<Menus> {
    let conn = zbus::blocking::Connection::session().ok()?;
    let mut menus: Menus = HashMap::new();
    let mut asked: HashSet<u32> = HashSet::new();
    let mut want: Vec<u32> = vec![0];
    for _ in 0..6 {
        want.retain(|g| asked.insert(*g));
        if want.is_empty() {
            break;
        }
        let reply = conn.call_method(Some(bus), path, Some("org.gtk.Menus"), "Start", &(want.clone(),)).ok()?;
        let groups: Vec<(u32, u32, Vec<Item>)> = reply.body().deserialize().ok()?;
        want.clear();
        for (g, m, items) in groups {
            for i in &items {
                for k in [":section", ":submenu"] {
                    if let Some((lg, _)) = link(i, k) {
                        want.push(lg);
                    }
                }
            }
            menus.insert((g, m), items);
        }
    }
    let _ = conn.call_method(Some(bus), path, Some("org.gtk.Menus"), "End", &(asked.into_iter().collect::<Vec<u32>>(),));
    Some(menus)
}

fn fetch(layouts: std::sync::Arc<Mutex<HashMap<Address, Vec<Node>>>>, addr: Address, bus: String, app_path: String, win_path: String) {
    std::thread::spawn(move || {
        let Some(menus) = load(&bus, &addr.1) else { return };
        let (mut next, mut acts) = (0, vec![]);
        let top = build(&menus, (0, 0), &mut next, &mut acts, 0);
        {
            let mut a = actions().lock().unwrap();
            a.retain(|(ad, _), _| ad != &addr);
            for (id, action, target) in acts {
                let (path, name) = match action.split_once('.') {
                    Some(("app", n)) => (app_path.clone(), n.to_string()),
                    Some(("win", n)) => (win_path.clone(), n.to_string()),
                    _ => continue,
                };
                a.insert((addr.clone(), id), (path, name, target));
            }
        }
        layouts.lock().unwrap().insert(addr, top);
        crate::appmenu::poke();
    });
}

/// Runs the GTK action behind menu item `id` (false if `addr` isn't a GTK menu).
pub fn activate(addr: &Address, id: i32) -> bool {
    let Some(bus) = addr.0.strip_prefix("gtk:") else { return false };
    let Some((path, name, target)) = actions().lock().unwrap().get(&(addr.clone(), id)).map(|(p, n, t)| (p.clone(), n.clone(), t.as_ref().and_then(|t| t.try_clone().ok()))) else { return true };
    let bus = bus.to_string();
    std::thread::spawn(move || {
        if let Ok(conn) = zbus::blocking::Connection::session() {
            let params: Vec<zbus::zvariant::Value> = target.into_iter().map(zbus::zvariant::Value::from).collect();
            let platform: HashMap<String, zbus::zvariant::Value> = HashMap::new();
            if let Err(e) = conn.call_method(Some(bus.as_str()), path.as_str(), Some("org.gtk.Actions"), "Activate", &(name.as_str(), params, platform)) {
                tracing::debug!("GTK action {name}: {e}");
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{OwnedValue, Structure, Value};

    fn item(pairs: Vec<(&str, Value<'static>)>) -> Item {
        pairs.into_iter().map(|(k, v)| (k.to_string(), OwnedValue::try_from(v).unwrap())).collect()
    }

    #[test]
    fn tree_from_groups() {
        assert_eq!(accel_text("<Primary><Shift>s"), "⌃⇧S");
        let sub = |g: u32, m: u32| Value::Structure(Structure::from((g, m)));
        let mut menus: Menus = HashMap::new();
        menus.insert((0, 0), vec![item(vec![("label", Value::from("_File")), (":submenu", sub(1, 0))])]);
        menus.insert((1, 0), vec![item(vec![(":section", sub(1, 1))]), item(vec![(":section", sub(1, 2))])]);
        menus.insert((1, 1), vec![item(vec![("label", Value::from("_New")), ("action", Value::from("app.new")), ("accel", Value::from("<Primary>n"))])]);
        menus.insert((1, 2), vec![item(vec![("label", Value::from("_Quit")), ("action", Value::from("app.quit"))])]);
        let (mut next, mut acts) = (0, vec![]);
        let top = build(&menus, (0, 0), &mut next, &mut acts, 0);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].label, "File");
        let kids: Vec<(&str, bool)> = top[0].children.iter().map(|n| (n.label.as_str(), n.separator)).collect();
        assert_eq!(kids, [("New", false), ("", true), ("Quit", false)]);
        assert_eq!(top[0].children[0].shortcut, "⌃N");
        assert_eq!(acts.iter().map(|a| a.1.as_str()).collect::<Vec<_>>(), ["app.new", "app.quit"]);
    }
}
