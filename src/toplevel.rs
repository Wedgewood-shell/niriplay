use std::collections::{HashMap, HashSet};
use wayland_client::backend::ObjectId;
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::State;

#[derive(Default)]
pub struct Window {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub outputs: HashSet<ObjectId>,
    pub fullscreen: bool,
    pub active: bool,
}

impl Window {
    pub fn update_state(&mut self, states: &[u8]) {
        let has = |state: State| {
            states
                .as_chunks::<4>()
                .0
                .contains(&(state as u32).to_ne_bytes())
        };
        self.fullscreen = has(State::Fullscreen);
        self.active = has(State::Activated);
    }
}

#[derive(Default)]
pub struct Windows {
    pub windows: HashMap<ObjectId, Window>,
    pub outputs: HashMap<ObjectId, String>,
}

impl Windows {
    pub fn fullscreen_on(
        &self,
        matched: &mut Option<ObjectId>,
        output: &str,
        app_id: Option<&str>,
        title: Option<&str>,
    ) -> bool {
        let covers_output = |w: &Window| {
            w.fullscreen
                && w.active
                && w.outputs
                    .iter()
                    .any(|id| self.outputs.get(id).is_some_and(|name| name == output))
        };
        if let Some(id) = matched.as_ref() {
            // On close, keep the prepared library visible until niri IPC confirms
            // the session ended. Closed handles are removed before focus updates.
            return self.windows.get(id).is_none_or(covers_output);
        }
        if app_id.is_none() && title.is_none() {
            return false;
        }
        if let Some((id, _)) = self.windows.iter().find(|(_, w)| {
            covers_output(w)
                && app_id.is_none_or(|id| w.app_id.as_deref() == Some(id))
                && title.is_none_or(|title| w.title.as_deref() == Some(title))
        }) {
            *matched = Some(id.clone());
            true
        } else {
            false
        }
    }
}
