use super::*;
use crate::model::tracking::{Command as Track, Document};
use std::collections::HashSet;

pub struct SourcePage {
    owner: Owner,
    revision: i64,
    origin: i64,
    direct: bool,
    child: bool,
    depth: usize,
    pub history: details::SessionHistory,
    pub expanded: HashSet<i64>,
    pub scroll: gpui::ScrollHandle,
}

impl Model {
    fn child_origin(&self) -> Option<(Owner, i64, i64)> {
        let run = self.run.as_ref()?;
        let (root, key, history) = self.tracking.session.as_ref()?;
        if self.page != Page::Run || run.context.damaged || root != &run.id {
            return None;
        }
        let link = run.context.links.iter().find(|l| {
            l.record.as_ref().is_some_and(|e| {
                matches!(e.kind.as_str(), "pi_session" | "workflow_hook")
                    && !e.session.is_empty()
                    && e.session == history.session
                    && e.id == history.anchor
                    && format!("{}:{}", l.task, e.id) == *key
            })
        })?;
        Some((
            self.details_owner(&link.task),
            link.record.as_ref()?.revision,
            history.anchor,
        ))
    }

    pub fn child_expanded(&self, key: &str, receipt: i64) -> bool {
        self.child_origin().is_some_and(|(owner, _, _)| {
            self.details
                .child_expanded
                .contains(&(owner, key.to_owned(), receipt))
        })
    }

    fn source_origin(&self) -> Option<(Owner, i64, i64, usize, Option<usize>)> {
        if self.page == Page::Run {
            let (owner, revision, origin) = self.child_origin()?;
            return Some((owner, revision, origin, self.details.sources.len(), None));
        }
        let viewer = self.viewer()?;
        let Document::Event(index) = *viewer.documents.last()? else {
            return None;
        };
        let event = self.run.as_ref()?.events.get(index)?;
        Some((
            self.details_owner(&viewer.task),
            event.revision,
            event.id,
            viewer.documents.len(),
            Some(index),
        ))
    }

    pub fn source_page(&self) -> Option<&SourcePage> {
        let (owner, revision, origin, depth, _) = self.source_origin()?;
        self.details.sources.last().filter(|p| {
            p.child == (self.page == Page::Run)
                && p.owner == owner
                && p.revision == revision
                && p.origin == origin
                && p.depth == depth
        })
    }

    pub fn source_question(&self, event: i64) -> Option<usize> {
        let page = self.source_page()?;
        let run = self.run.as_ref()?;
        if page.child
            || run.terminal
            || run.context.read_only
            || run.context.damaged
            || page.revision != run.context.revision
            || !matches!(self.agent_origin, Page::Run | Page::Details)
        {
            return None;
        }
        let request = page
            .history
            .events
            .iter()
            .find(|e| e.id == event && e.kind == "decision_requested" && !e.call.is_empty())?;
        self.pending(self.agent_origin)
            .iter()
            .position(|decision| decision.id == request.call)
    }

    pub(super) fn source_command(&mut self, command: Command) -> Result<()> {
        if let Command::OpenSession {
            task,
            revision,
            event,
            index,
        } = command
        {
            let run = self.run.as_ref().context("请先打开任务。")?;
            ensure!(
                !run.context.damaged
                    && run.id == task
                    && matches!(self.page, Page::Details | Page::Run)
                    && run.events.get(index).is_some_and(|e| e.id == event
                        && e.revision == revision
                        && !e.session.is_empty()),
                "会话定位已失效，请刷新。"
            );
            self.tracking_command(Track::View(Document::Event(index)))?;
            self.details.sources.clear();
            return self.load_source(event, true);
        }
        let (_, _, origin, _, _) = self.source_origin().context("请先打开来源事件。")?;
        match command {
            Command::ChildReceipt {
                key,
                anchor,
                receipt,
                expand,
            } => {
                let (owner, _, current) = self.child_origin().context("子会话已切换。")?;
                ensure!(
                    current == anchor
                        && self.source_page().is_none()
                        && self
                            .tracking
                            .session
                            .as_ref()
                            .is_some_and(|(_, selected, history)| selected == &key
                                && history.incoming.iter().any(
                                    |m| m.receipt == receipt && (expand || m.sender.is_some())
                                )),
                    "来源回执已失效。"
                );
                if expand {
                    let item = (owner, key, receipt);
                    if !self.details.child_expanded.remove(&item) {
                        self.details.child_expanded.insert(item);
                    }
                    Ok(())
                } else {
                    self.details.sources.clear();
                    self.load_source(receipt, false)
                }
            }
            Command::Source(receipt) => {
                if let Some(page) = self.source_page() {
                    ensure!(
                        page.history
                            .incoming
                            .iter()
                            .any(|m| m.receipt == receipt && m.sender.is_some()),
                        "来源回执已失效。"
                    );
                } else {
                    ensure!(
                        self.page == Page::Agent && receipt == origin,
                        "来源事件已切换。"
                    );
                    self.details.sources.clear();
                }
                self.load_source(receipt, false)
            }
            Command::AnswerSource(event) => {
                let index = self.source_question(event).context("待答请求已失效。")?;
                self.perform(crate::model::Action::CloseAgent)?;
                self.details.sources.clear();
                self.go(Page::Decision)?;
                self.request(index)
            }
            Command::ReturnSource => {
                ensure!(self.source_page().is_some(), "来源记录已关闭。");
                if self.page == Page::Run {
                    self.details.sources.pop();
                    return Ok(());
                }
                self.tracking_command(Track::Back)?;
                if self.details.sources.pop().is_some_and(|page| page.direct) {
                    self.tracking_command(Track::Back)?;
                }
                Ok(())
            }
            Command::ExpandReceipt(id) => {
                ensure!(
                    self.source_page()
                        .is_some_and(|p| p.history.hooks.contains_key(&id)
                            || p.history.incoming.iter().any(|m| m.receipt == id)),
                    "消息已失效。"
                );
                let page = self
                    .details
                    .sources
                    .last_mut()
                    .context("来源记录已关闭。")?;
                if !page.expanded.insert(id) {
                    page.expanded.remove(&id);
                }
                Ok(())
            }
            _ => anyhow::bail!("未知来源操作。"),
        }
    }

    fn load_source(&mut self, receipt: i64, direct: bool) -> Result<()> {
        let (owner, revision, origin, depth, _) =
            self.source_origin().context("请先打开来源事件。")?;
        self.spawn("核对来源会话", move |repo| {
            ensure!(owner.project.as_deref() == Some(repo), "项目已切换。");
            let history = details::session_history(repo, &owner.task, revision, receipt)?;
            Ok(Update::Details(Box::new(Response::Source(
                owner, revision, origin, depth, direct, history,
            ))))
        })
    }

    pub(super) fn receive_source(
        &mut self,
        owner: Owner,
        revision: i64,
        origin: i64,
        depth: usize,
        direct: bool,
        history: details::SessionHistory,
    ) -> Result<()> {
        let (current, rev, event, level, index) =
            self.source_origin().context("来源记录已关闭。")?;
        ensure!(
            current == owner && rev == revision && event == origin && depth == level,
            "来源记录已切换。"
        );
        // Keep the live form and the original event intact. Each level gets its
        // own viewer frame, so closing the viewer also invalidates the chain.
        if let Some(index) = index {
            self.tracking_command(Track::View(Document::Event(index)))?;
        }
        let scroll = gpui::ScrollHandle::new();
        self.details.sources.push(SourcePage {
            owner,
            revision,
            origin,
            direct,
            child: index.is_none(),
            depth: depth + 1,
            history,
            expanded: HashSet::new(),
            scroll,
        });
        Ok(())
    }
}
