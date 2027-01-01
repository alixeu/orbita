use super::*;
impl Desktop {
    pub(in crate::desktop) fn live_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.model.page != Page::Run {
            return false;
        }
        match key {
            "up" | "down" if matches!(self.live.view, View::Graph | View::Time) => {
                let Some(run) = self.model.run.as_ref() else {
                    return false;
                };
                let nodes = timeline::executions(run);
                let facts = Records::new(run, &nodes, None);
                let mut rows =
                    timeline::Lanes::cached(&nodes, &facts, &mut self.live.geometry).rows;
                if rows.is_empty() {
                    return false;
                }
                if self.live.view == View::Time {
                    rows.sort_by_key(|&i| nodes[i].at);
                }
                let current = rows
                    .iter()
                    .position(|&i| Some(&nodes[i].id) == self.live.inspect.as_ref());
                let index = match (current, key) {
                    (Some(i), "up") => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(rows.len() - 1),
                    (None, "up") => rows.len() - 1,
                    _ => 0,
                };
                let id = nodes[rows[index]].id.clone();
                self.live.select_evidence(id);
                self.live.center_inspected = true;
                self.remember_live_location(window, cx);
                if self.live.view == View::Time {
                    // The timeline’s dependency canvas is the first scroll child.
                    self.live.timeline_scroll.scroll_to_item(index + 1);
                }
            }
            "enter"
                if self.live.inspect.is_some()
                    && self.focus.is_focused(window)
                    && matches!(self.live.view, View::Graph | View::Time) =>
            {
                if let Some(id) = self.live.inspect.clone() {
                    self.open_execution(id, window, cx);
                }
            }
            "escape" if self.live.more.is_some() => self.close_live_menu(window, cx),
            "escape" if self.live.hook_menu.is_some() => self.live.hook_menu = None,
            "escape" if self.live.inspect.is_some() => self.close_evidence(window, cx),
            "escape" if self.live.view != View::Graph => {
                self.live.switch_view(View::Graph);
                self.remember_live_location(window, cx);
            }
            "0" | "+" | "=" | "-" if self.live.view == View::Time => {
                self.live.time_zoom = match key {
                    "0" => 0,
                    "-" => self.live.time_zoom.saturating_sub(1),
                    _ => (self.live.time_zoom + 1).min(8),
                };
                self.live.time_offset = 0.;
            }
            "0" | "escape" => self.live.reset(),
            "+" | "=" => self.live.zoom_by(1.25, None),
            "-" => self.live.zoom_by(0.8, None),
            _ => return false,
        }
        cx.notify();
        true
    }
}
