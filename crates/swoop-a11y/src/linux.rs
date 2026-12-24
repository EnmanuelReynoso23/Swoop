//! AT-SPI2 over D-Bus.

use std::collections::HashMap;

use async_trait::async_trait;
use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::collection::CollectionProxy;
use atspi::proxy::component::ComponentProxy;
use atspi::zbus;
use atspi::{
    AccessibilityConnection, CoordType, MatchType, ObjectMatchRule, ObjectRefOwned, Role,
    SortOrder, State, StateSet,
};
use futures::future::join_all;
use swoop_core::{Accessibility, Rect, UiElement};

/// The most matches asked of one window; the list sent to the model is shorter.
const MAX_MATCHES: i32 = 400;

/// Roles a person can click, type into or select.
const INTERACTIVE: &[Role] = &[
    Role::Button,
    Role::ToggleButton,
    Role::PushButtonMenu,
    Role::CheckBox,
    Role::RadioButton,
    Role::ComboBox,
    Role::Entry,
    Role::PasswordText,
    Role::Text,
    Role::SpinButton,
    Role::Slider,
    Role::Link,
    Role::Menu,
    Role::MenuItem,
    Role::CheckMenuItem,
    Role::RadioMenuItem,
    Role::PageTab,
    Role::Icon,
    Role::ListItem,
    Role::TreeItem,
    Role::TableCell,
];

/// Roles that come in hundreds (cells, rows): listed after everything else so
/// buttons and fields always fit in the model's list.
fn is_bulk(role: Role) -> bool {
    matches!(
        role,
        Role::TableCell | Role::ListItem | Role::TreeItem | Role::Icon
    )
}

/// Wayland apps do not know where their window is, so they report boxes relative to
/// it. This places them on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    /// The window on the screen, from the compositor.
    on_screen: Rect,
    /// The same window in the app's own window coordinates.
    in_app: Rect,
    /// How many of the app's units make one of its window's (see [`AtSpi::web_zoom`]).
    zoom: f64,
}

impl Placement {
    /// Where a box in app coordinates is on the screen. Apps that work in real
    /// pixels (XWayland on a scaled monitor) are brought to the screen's size.
    fn place(&self, (x, y, w, h): (i32, i32, i32, i32)) -> Rect {
        let unzoomed = |v: i32| (v as f64 / self.zoom).round() as i32;
        let (x, y, w, h) = (unzoomed(x), unzoomed(y), unzoomed(w), unzoomed(h));
        let ratio = |screen: u32, app: u32| {
            let r = screen as f64 / app.max(1) as f64;
            // A frame or a shadow makes a small difference; that is not scaling.
            if (0.9..1.1).contains(&r) {
                1.0
            } else {
                r
            }
        };
        let sx = ratio(self.on_screen.width, self.in_app.width);
        let sy = ratio(self.on_screen.height, self.in_app.height);
        Rect {
            x: self.on_screen.x + ((x - self.in_app.x) as f64 * sx).round() as i32,
            y: self.on_screen.y + ((y - self.in_app.y) as f64 * sy).round() as i32,
            width: (w as f64 * sx).round() as u32,
            height: (h as f64 * sy).round() as u32,
        }
    }
}

/// The factor between two boxes of the same area; 1 unless both sides agree on it.
fn zoom_between(page: (i32, i32, i32, i32), pane: (i32, i32, i32, i32)) -> f64 {
    if pane.2 <= 0 || pane.3 <= 0 {
        return 1.0;
    }
    let (w, h) = (page.2 as f64 / pane.2 as f64, page.3 as f64 / pane.3 as f64);
    if w > 1.05 && (w - h).abs() < 0.03 {
        w
    } else {
        1.0
    }
}

pub struct AtSpi {
    conn: AccessibilityConnection,
}

impl AtSpi {
    pub async fn connect(enable: bool) -> Result<Self, String> {
        if enable {
            if let Err(e) = atspi::connection::set_session_accessibility(true).await {
                tracing::debug!("could not turn accessibility on: {e}");
            }
        }
        let conn = AccessibilityConnection::new()
            .await
            .map_err(|e| format!("no accessibility bus: {e}"))?;
        Ok(Self { conn })
    }

    fn bus(&self) -> &zbus::Connection {
        self.conn.connection()
    }

    async fn accessible(&self, obj: &ObjectRefOwned) -> Option<AccessibleProxy<'static>> {
        AccessibleProxy::builder(self.bus())
            .destination(obj.name()?.to_owned())
            .ok()?
            .path(obj.path().to_owned())
            .ok()?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .ok()
    }

    async fn component(&self, obj: &ObjectRefOwned) -> Option<ComponentProxy<'static>> {
        ComponentProxy::builder(self.bus())
            .destination(obj.name()?.to_owned())
            .ok()?
            .path(obj.path().to_owned())
            .ok()?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .ok()
    }

    async fn collection(&self, obj: &ObjectRefOwned) -> Option<CollectionProxy<'static>> {
        CollectionProxy::builder(self.bus())
            .destination(obj.name()?.to_owned())
            .ok()?
            .path(obj.path().to_owned())
            .ok()?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .ok()
    }

    /// The process behind an object's bus name.
    async fn pid(&self, obj: &ObjectRefOwned) -> Option<i64> {
        let name = obj.name()?.to_string();
        let reply = self
            .bus()
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &name,
            )
            .await
            .ok()?;
        reply.body().deserialize::<u32>().ok().map(i64::from)
    }

    /// The active window and, on Hyprland, how to place its elements.
    async fn target(&self) -> Result<(ObjectRefOwned, Option<Placement>), String> {
        if !swoop_hyprland::available() {
            return Ok((self.active_window(None).await?, None));
        }
        let win = swoop_hyprland::active_window()?.ok_or("no active window")?;
        // On Wayland an app can go on calling its window active after losing the
        // focus, so only the process the compositor names is asked.
        let window = self.active_window(Some(win.pid)).await?;
        let (x, y, w, h) = self
            .component(&window)
            .await
            .ok_or("the active window has no box")?
            .get_extents(CoordType::Window)
            .await
            .map_err(|e| e.to_string())?;
        if w <= 0 || h <= 0 {
            return Err("the active window has no box".into());
        }
        let place = Placement {
            on_screen: win.rect(),
            in_app: Rect {
                x,
                y,
                width: w as u32,
                height: h as u32,
            },
            zoom: 1.0,
        };
        Ok((window, Some(place)))
    }

    /// The window that has the focus: the top-level of some app whose state says
    /// `Active`. Swoop's own windows are skipped.
    /// With `pid`, only that process's windows.
    async fn active_window(&self, pid: Option<i64>) -> Result<ObjectRefOwned, String> {
        let root = self
            .conn
            .root_accessible_on_registry()
            .await
            .map_err(|e| e.to_string())?;
        let apps = root.get_children().await.map_err(|e| e.to_string())?;
        let per_app = join_all(apps.iter().map(|app| async move {
            if pid.is_some() && self.pid(app).await != pid {
                return None;
            }
            let proxy = self.accessible(app).await?;
            let name = proxy.name().await.unwrap_or_default();
            if name.to_ascii_lowercase().starts_with("swoop") {
                return None;
            }
            let windows = proxy.get_children().await.ok()?;
            let states = join_all(windows.iter().map(|w| async move {
                let p = self.accessible(w).await?;
                p.get_state().await.ok()
            }))
            .await;
            windows
                .into_iter()
                .zip(states)
                .find(|(_, s)| s.is_some_and(|s| s.contains(State::Active)))
                .map(|(w, _)| w)
        }))
        .await;
        per_app
            .into_iter()
            .flatten()
            .next()
            .ok_or_else(|| "no active window exposes its elements".to_string())
    }

    /// Objects of `window` that have all of `states`, in reading order. (Roles
    /// are filtered by the caller: AT-SPI wants them as a bit array, which the
    /// match rule type cannot express.)
    async fn matches(
        &self,
        window: &ObjectRefOwned,
        states: &[State],
        count: i32,
    ) -> Result<Vec<ObjectRefOwned>, String> {
        let collection = self
            .collection(window)
            .await
            .ok_or("the active window has no Collection interface")?;
        // Unused criteria must be "all of nothing": the server rejects every
        // object for a criterion whose match type is left invalid.
        let rule = ObjectMatchRule::builder()
            .states(states.iter().copied(), MatchType::All)
            .attributes(Default::default(), MatchType::All)
            .roles(&[], MatchType::All)
            .interfaces(Vec::<atspi::Interface>::new(), MatchType::All)
            .build();
        collection
            // `traverse`: search the whole subtree, not just the window's children.
            .get_matches(rule, SortOrder::Canonical, count, true)
            .await
            .map_err(|e| e.to_string())
    }

    /// On a scaled Wayland monitor Chromium gives the boxes of its own buttons in
    /// logical pixels but those inside a page in real ones. The page's box and that
    /// of the pane it fills are the same area, so they tell the factor.
    async fn web_zoom(&self, page: &ObjectRefOwned) -> Option<f64> {
        let pane = self.accessible(page).await?.parent().await.ok()?;
        let (page, pane) = futures::join!(self.component(page), self.component(&pane));
        let (page, pane) = (page?, pane?);
        let (page, pane) = futures::join!(
            page.get_extents(CoordType::Window),
            pane.get_extents(CoordType::Window)
        );
        Some(zoom_between(page.ok()?, pane.ok()?))
    }

    /// The zoom of every object inside a page.
    async fn zooms(
        &self,
        found: &[ObjectRefOwned],
        roles: &[Option<Role>],
    ) -> HashMap<String, f64> {
        let mut zooms = HashMap::new();
        for (page, _) in found
            .iter()
            .zip(roles)
            .filter(|(_, r)| **r == Some(Role::DocumentWeb))
        {
            if zooms.contains_key(&page.path().to_string()) {
                continue; // A frame inside a page that is done.
            }
            let Some(zoom) = self.web_zoom(page).await.filter(|z| *z != 1.0) else {
                continue;
            };
            let inside = self
                .matches(page, &[State::Showing, State::Visible], MAX_MATCHES)
                .await
                .unwrap_or_default();
            zooms.extend(inside.iter().map(|o| (o.path().to_string(), zoom)));
        }
        zooms
    }

    async fn role(&self, obj: &ObjectRefOwned) -> Option<Role> {
        self.accessible(obj).await?.get_role().await.ok()
    }

    async fn element(
        &self,
        obj: &ObjectRefOwned,
        role: Role,
        place: Option<Placement>,
    ) -> Option<(Role, UiElement)> {
        let (acc, comp) = futures::join!(self.accessible(obj), self.component(obj));
        let (acc, comp) = (acc?, comp?);
        let coords = if place.is_some() {
            CoordType::Window
        } else {
            CoordType::Screen
        };
        let (name, states, extents) =
            futures::join!(acc.name(), acc.get_state(), comp.get_extents(coords));
        let states: StateSet = states.ok()?;
        let (x, y, w, h) = extents.ok()?;
        if w <= 0 || h <= 0 {
            return None;
        }
        let rect = match place {
            Some(p) => p.place((x, y, w, h)),
            None => Rect {
                x,
                y,
                width: w as u32,
                height: h as u32,
            },
        };
        let password = role == Role::PasswordText;
        Some((
            role,
            UiElement {
                id: 0,
                role: role.name().to_string(),
                name: name.unwrap_or_default(),
                rect,
                focused: states.contains(State::Focused),
                password,
                editable: states.contains(State::Editable),
            },
        ))
    }
}

#[async_trait]
impl Accessibility for AtSpi {
    async fn snapshot(&self) -> Result<Vec<UiElement>, String> {
        let (window, place) = self.target().await?;
        let found = self
            .matches(&window, &[State::Showing, State::Visible], MAX_MATCHES)
            .await?;
        let roles = join_all(found.iter().map(|o| self.role(o))).await;
        let zooms = match place {
            Some(_) => self.zooms(&found, &roles).await,
            None => HashMap::new(),
        };
        let wanted = found
            .iter()
            .zip(roles)
            .filter_map(|(o, r)| r.filter(|r| INTERACTIVE.contains(r)).map(|r| (o, r)))
            .map(|(o, r)| {
                let zoom = zooms.get(&o.path().to_string()).copied().unwrap_or(1.0);
                (o, r, place.map(|p| Placement { zoom, ..p }))
            });
        let mut elements: Vec<(Role, UiElement)> =
            join_all(wanted.map(|(o, r, p)| self.element(o, r, p)))
                .await
                .into_iter()
                .flatten()
                .collect();
        // Buttons and fields first, then cells and items; each in reading order
        // (rows of 8 px, so a row of slightly misaligned widgets stays a row).
        elements.sort_by_key(|(role, e)| (is_bulk(*role), e.rect.y / 8, e.rect.x));
        Ok(elements.into_iter().map(|(_, e)| e).collect())
    }

    async fn focused(&self) -> Option<UiElement> {
        let (window, place) = self.target().await.ok()?;
        let found = self.matches(&window, &[State::Focused], 1).await.ok()?;
        let obj = found.first()?;
        let (_, e) = self.element(obj, self.role(obj).await?, place).await?;
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn window_boxes_move_to_where_the_window_is() {
        let p = Placement {
            on_screen: rect(62, 13, 1205, 694),
            in_app: rect(0, 0, 1205, 694),
            zoom: 1.0,
        };
        assert_eq!(p.place((10, 20, 100, 30)), rect(72, 33, 100, 30));
    }

    #[test]
    fn apps_in_real_pixels_are_scaled_to_the_screen() {
        let p = Placement {
            on_screen: rect(100, 0, 800, 600),
            in_app: rect(0, 0, 1200, 900),
            zoom: 1.0,
        };
        assert_eq!(p.place((300, 150, 60, 30)), rect(300, 100, 40, 20));
    }

    #[test]
    fn page_content_is_brought_to_the_window_units() {
        let zoom = zoom_between((0, 138, 1785, 903), (0, 92, 1190, 602));
        let p = Placement {
            on_screen: rect(62, 13, 1205, 694),
            in_app: rect(0, 0, 1205, 694),
            zoom,
        };
        assert_eq!(p.place((150, 300, 60, 30)), rect(162, 213, 40, 20));
        // Sides that disagree say nothing about zoom (a small frame, say).
        assert_eq!(zoom_between((0, 0, 900, 200), (0, 0, 600, 400)), 1.0);
        assert_eq!(zoom_between((0, 0, 600, 400), (0, 0, 600, 400)), 1.0);
    }

    #[test]
    fn a_frame_is_not_taken_for_scaling() {
        let p = Placement {
            on_screen: rect(0, 0, 800, 600),
            in_app: rect(0, 0, 810, 606),
            zoom: 1.0,
        };
        assert_eq!(p.place((300, 150, 60, 30)), rect(300, 150, 60, 30));
    }
}
