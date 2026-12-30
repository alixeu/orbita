use super::*;
use crate::model::review::{self, Review};

#[derive(Clone, Debug, PartialEq)]
pub enum Document {
    Snapshot,
    Brief,
    Role(usize),
    Event(usize),
    Decisions(usize),
    Files(usize),
    File(usize, usize),
}

/// Evidence has a separate navigation stack. It never opens a live action
/// form, changes the selected task or uses a mutable working-tree diff.
pub struct Viewer {
    pub task: String,
    pub documents: Vec<Document>,
    pub files: Option<(usize, Review)>,
}

impl Model {
    pub fn viewer(&self) -> Option<&Viewer> {
        self.tracking.viewer.as_ref().filter(|v| {
            self.page == Page::Agent
                && self.agent == usize::MAX
                && self.run.as_ref().is_some_and(|run| run.id == v.task)
        })
    }

    fn push_document(&mut self, doc: Document) -> Result<()> {
        if self.viewer().is_none() {
            ensure!(
                matches!(self.page, Page::Run | Page::Details | Page::Review),
                "请先打开任务。"
            );
            self.tracking.viewer = Some(Viewer {
                task: self.run_id()?,
                documents: vec![],
                files: None,
            });
            self.agent_origin = self.page;
            self.agent = usize::MAX;
            self.page = Page::Agent;
        }
        self.tracking.viewer.as_mut().unwrap().documents.push(doc);
        Ok(())
    }

    pub(super) fn close_document(&mut self) -> Result<()> {
        ensure!(self.viewer().is_some(), "请先打开任务记录。");
        let stack = &mut self.tracking.viewer.as_mut().unwrap().documents;
        stack.pop();
        if stack.is_empty() {
            self.page = self.agent_origin;
            self.tracking.viewer = None;
        }
        Ok(())
    }

    pub(super) fn show_files(&mut self, index: usize, review: Review) -> Result<()> {
        self.push_document(Document::Files(index))?;
        self.tracking.viewer.as_mut().unwrap().files = Some((index, review));
        Ok(())
    }

    pub(super) fn view_document(&mut self, doc: Document) -> Result<()> {
        let run = self.run.as_ref().context("请先打开任务。")?;
        match doc {
            Document::Role(i) => ensure!(
                self.snapshot.as_ref().is_some_and(|s| i < s.roles.len()),
                "此角色的快照不可用。"
            ),
            Document::Event(i) | Document::Decisions(i) => {
                ensure!(i < run.events.len(), "没有此事件。")
            }
            Document::Files(i) => {
                let event = run.events.get(i).context("没有此事件。")?;
                let id = run.id.clone();
                let revision = event.revision;
                let head = event.head.clone().context("事件没有绑定提交。")?;
                return self.spawn("核对任务提交", move |repo| {
                    let files = review::inspect_candidate(repo, &id, revision, &head)?;
                    Ok(Update::Tracking(Box::new(Response::Files(id, i, files))))
                });
            }
            Document::File(i, file) => {
                ensure!(
                    self.viewer()
                        .and_then(|v| v.files.as_ref())
                        .is_some_and(|(owner, review)| *owner == i && file < review.files.len()),
                    "该版本没有此文件。"
                );
            }
            Document::Snapshot | Document::Brief => {}
        }
        self.push_document(doc)
    }
}
