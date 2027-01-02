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
                let lanes = timeline::Lanes::cached(&nodes, &facts, &mut self.live.geometry);
                let mut rows = lanes.rows.clone();
                if rows.is_empty() {
                    return false;
                }
                if self.live.view == View::Time {
                    rows.sort_by_key(|&i| nodes[i].at);
                }
                let in_score = self.palette.experimental && self.live.view == View::Time;
                let current = if in_score {
                    let selected = self.live.time_selection();
                    lanes.selected_row(&rows, &nodes, selected)
                } else {
                    rows.iter()
                        .position(|&i| Some(&nodes[i].id) == self.live.inspect.as_ref())
                };
                let index = match (current, key) {
                    (Some(i), "up") => i.saturating_sub(1),
                    (Some(i), _) => (i + 1).min(rows.len() - 1),
                    (None, "up") => rows.len() - 1,
                    _ => 0,
                };
                if in_score && self.live.time_zoom > 0 {
                    self.center_time(&lanes, &nodes, nodes[rows[index]].at);
                }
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
            "escape" if self.live.replay.is_some() => self.live.replay = None,
            "escape" if self.live.inspect.is_some() => self.close_evidence(window, cx),
            "escape" if self.live.view != View::Graph => {
                self.live.switch_view(View::Graph);
                self.remember_live_location(window, cx);
            }
            "0" | "+" | "=" | "-" if self.live.view == View::Time => {
                self.zoom_time(key);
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
