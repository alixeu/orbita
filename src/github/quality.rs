//! Automated scanning may propose a scoped fix. Implementation still needs operator approval.
use super::Github;
use crate::store::{GithubWork, TaskMode};
use crate::{now, positive_id, string};
use anyhow::{Context, Result};
use serde_json::{Value, json};

impl Github<'_> {
    pub(super) fn propose_security_fix(&self, binding: &Value) -> Result<Value> {
        if self.command_workflow(TaskMode::Development)?.is_none() {
            return Ok(json!({"proposal":null}));
        }
        let next_at = self.rt.store.meta("security_scan_after")?;
        if next_at.as_i64().is_some_and(|at| at > now()) {
            return Ok(json!({"next_at":next_at}));
        }
        let target = format!("refs/heads/{}", self.cfg.branch);
        let encoded: String = form_urlencoded::byte_serialize(target.as_bytes()).collect();
        let alerts = self.list(
            &format!("/code-scanning/alerts?state=open&ref={encoded}&per_page=100"),
            "code scanning alert",
        )?;
        let in_scope = crate::settings::file_scope(&self.rt.settings.auto_paths)?;
        let mut proposal = None;
        for alert in alerts {
            let instance = &alert["most_recent_instance"];
            if alert["state"] != "open" || instance["ref"] != target {
                continue;
            }
            let number = positive_id(&alert["number"]).context("Expected alert number.")?;
            let Some(path) = instance["location"]["path"]
                .as_str()
                .filter(|path| in_scope(path))
            else {
                continue;
            };
            let rule = string(&alert["rule"], "id")?;
            let spec = json!({"title":format!("跟进代码扫描告警 #{number}"),
                "objective":format!("核对 {path} 中的代码扫描告警 #{number}（规则 {rule}），实施防御性修复。"),
                "constraints":"遵守仓库可修改范围。保留既有接口和安全检查。",
                "acceptance_criteria":"相关行为通过回归检查。记录与本次告警关联的候选提交和扫描结果。"});
            let origin = json!({"kind":"security_alert","number":number,"repository_id":binding["repository_id"],
                "initiator":"security-scan","github_reader_id":binding["actor"],
                "observation":{"number":number,"rule":rule,"severity":alert["rule"]["security_severity_level"],
                "tool":alert["tool"]["name"],"ref":target,"location":instance["location"],"commit":instance["commit_sha"]}});
            let Some((task, created)) =
                self.admit_command(&spec, GithubWork::SecurityProposal(path), origin)?
            else {
                return Ok(json!({"proposal":null}));
            };
            if created {
                proposal = Some(task.id);
                break;
            }
        }
        let next = now() + self.rt.settings.scan_interval;
        self.rt
            .store
            .set_meta("security_scan_after", &json!(next))?;
        Ok(json!({"proposal":proposal,"next_at":next}))
    }
}
