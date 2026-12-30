use super::*;

pub struct Change {
    pub id: String,
    pub key: String,
    pub before: String,
    pub after: String,
    pub manual: bool,
}

pub fn can_review(d: &Design, source: &str, id: &str) -> bool {
    id != source
        && d.role(id).is_object()
        && !d.is_web(id)
        && !hooks(d.role(id), "after_agent")
            .iter()
            .any(|h| h["handler"] == "run_checks")
}
fn closing(d: &Design, source: &str) -> Option<String> {
    // A misplaced project check after the reviewer is a repairable ordering
    // error. Keep the reviewer's identity while moving the check before it.
    let last = hooks(d.role(source), "after_agent")
        .iter()
        .rev()
        .find(|h| source != d.entry() || h["handler"] != "run_checks")?;
    let id = last["handler"].as_str()?.strip_prefix("agent:")?;
    (last["async"] != true && can_review(d, source, id)).then(|| id.into())
}

impl State {
    pub fn delivery_changes(&self, d: &Design) -> Vec<Change> {
        let mut result = vec![];
        if self.source != d.entry() || self.code == d.code() {
            return result;
        }
        for (id, base, next) in [
            (
                d.entry(),
                entry_template(d.code()),
                entry_template(self.code),
            ),
            (
                self.reviewer.as_deref().unwrap_or_default(),
                review_template(d.code()),
                review_template(self.code),
            ),
        ] {
            if id.is_empty() {
                continue;
            }
            for key in ["name", "description", "prompt"] {
                let raw = setting(d.role(id), key);
                let before = if key == "prompt" {
                    relations::split(&raw).0.to_owned()
                } else {
                    raw
                };
                let after = setting(&next, key);
                if before == after {
                    continue;
                }
                let manual = base[key] != before;
                result.push(Change {
                    id: id.into(),
                    key: key.into(),
                    before,
                    after,
                    manual,
                });
            }
        }
        result
    }

    pub fn projected_delivery(&self, d: &Design) -> Result<Design> {
        let mut next = d.clone();
        let root = self.source == d.entry();
        let id = if let Some(id) = &self.reviewer {
            ensure!(
                can_review(d, &self.source, id),
                "请指定另一位不执行项目检查的非检索角色。"
            );
            id.clone()
        } else {
            let id = fresh(d, "review");
            next.raw["roles"][&id] = review_template(self.code);
            next.faces.insert(id.clone(), 16);
            id
        };
        for c in self.delivery_changes(d) {
            if c.manual && !self.replacements.contains(&(c.id.clone(), c.key.clone())) {
                continue;
            }
            let role = &mut next.raw["roles"][&c.id];
            if c.key == "prompt" {
                let (_, calls) = relations::split(role["prompt"].as_str().unwrap_or_default());
                role["prompt"] = json!(relations::compile(&c.after, &calls));
            } else {
                role[&c.key] = json!(c.after);
            }
        }
        let mut list = hooks(d.role(&self.source), "after_agent").to_vec();
        let check = list.iter().find(|v| v["handler"] == "run_checks").cloned();
        if root {
            list.retain(|v| v["handler"] != "run_checks");
        }
        // Only the final synchronous independent check is replaceable. Earlier
        // checks and unrelated notifications, even to the same role, are kept.
        let mut review = if closing(d, &self.source).is_some() {
            list.pop().unwrap()
        } else {
            json!({})
        };
        // Named declarations share one action across all of their sources.
        // A reviewer change is local to this delivery, never a group edit.
        let handler = format!("agent:{id}");
        if review["handler"] != handler
            && let Some(name) = review["name"].as_str()
            && d.hooks()
                .iter()
                .filter(|h| rules::raw(d, h)["name"] == name)
                .nth(1)
                .is_some()
        {
            review
                .as_object_mut()
                .context("无效的复核规则。")?
                .remove("name");
        }
        review["handler"] = json!(handler);
        if root && self.code {
            list.push(check.unwrap_or_else(|| json!({"handler":"run_checks"})));
        }
        list.push(review);
        next.raw["roles"][&self.source]["hooks"]["after_agent"] = json!(list);
        Ok(next)
    }
}
impl Model {
    pub(super) fn open_delivery(
        &mut self,
        source: String,
        code: bool,
        chosen: Option<String>,
    ) -> Result<()> {
        let d = self.studio.design()?;
        ensure!(!d.is_web(&source), "检索角色请使用返回前核验引用。");
        let reviewer = chosen.or_else(|| closing(d, &source));
        self.studio.inspector = State {
            screen: Screen::Delivery,
            source,
            code,
            reviewer,
            ..Default::default()
        };
        Ok(())
    }
    pub(super) fn accept_delivery(&mut self) -> Result<()> {
        let d = self.studio.design()?;
        let s = &self.studio.inspector;
        let next = s.projected_delivery(d)?;
        if s.source == d.entry() {
            let steps = hooks(next.role(&s.source), "after_agent");
            let handler = &steps.last().context("请选择终审人。")?["handler"];
            ensure!(
                !steps[..steps.len() - 1]
                    .iter()
                    .any(|v| v["handler"] == *handler),
                "此角色已在同一事件中被调用，请换一位终审人或先调整已有规则。"
            );
        }
        self.finish_inspector(next)
    }
}
