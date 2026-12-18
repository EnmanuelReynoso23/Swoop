//! AT-SPI2 over D-Bus.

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

    /// The window that has the focus: the top-level of some app whose state says
    /// `Active`. Swoop's own windows are skipped.
    async fn active_window(&self) -> Result<ObjectRefOwned, String> {
        let root = self
            .conn
            .root_accessible_on_registry()
            .await
            .map_err(|e| e.to_string())?;
        let apps = root.get_children().await.map_err(|e| e.to_string())?;
        let per_app = join_all(apps.iter().map(|app| async move {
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

    async fn role(&self, obj: &ObjectRefOwned) -> Option<Role> {
        self.accessible(obj).await?.get_role().await.ok()
    }

    async fn element(&self, obj: &ObjectRefOwned, role: Role) -> Option<(Role, UiElement)> {
        let (acc, comp) = futures::join!(self.accessible(obj), self.component(obj));
        let (acc, comp) = (acc?, comp?);
        let (name, states, extents) = futures::join!(
            acc.name(),
            acc.get_state(),
            comp.get_extents(CoordType::Screen)
        );
        let states: StateSet = states.ok()?;
        let (x, y, w, h) = extents.ok()?;
        if w <= 0 || h <= 0 {
            return None;
        }
        let password = role == Role::PasswordText;
        Some((
            role,
            UiElement {
                id: 0,
                role: role.name().to_string(),
                name: name.unwrap_or_default(),
                rect: Rect {
                    x,
                    y,
                    width: w as u32,
                    height: h as u32,
                },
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
        let window = self.active_window().await?;
        let found = self
            .matches(&window, &[State::Showing, State::Visible], MAX_MATCHES)
            .await?;
        let roles = join_all(found.iter().map(|o| self.role(o))).await;
        let wanted = found
            .iter()
            .zip(roles)
            .filter_map(|(o, r)| r.filter(|r| INTERACTIVE.contains(r)).map(|r| (o, r)));
        let mut elements: Vec<(Role, UiElement)> =
            join_all(wanted.map(|(o, r)| self.element(o, r)))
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
        let window = self.active_window().await.ok()?;
        let found = self.matches(&window, &[State::Focused], 1).await.ok()?;
        let obj = found.first()?;
        let (_, e) = self.element(obj, self.role(obj).await?).await?;
        Some(e)
    }
}
