//! Conservative local starter selection. This only proposes editable roles
//! and declarations. Free-form authoring remains an explicit chat operation.

#[derive(Debug)]
pub struct Plan {
    pub research: bool,
    pub public: bool,
    pub citations: bool,
    pub review: bool,
    pub handoff: bool,
    pub limitation: Option<&'static str>,
}

fn any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

// Keep the two sides of a mixed instruction separate. A denial of a
// capability vetoes positive mentions of that capability in other clauses.
#[derive(Default)]
struct Request {
    wanted: Vec<String>,
    denied: Vec<String>,
}

impl Request {
    fn parse(text: &str) -> Self {
        let mut result = Self::default();
        for clause in text.split([
            '，', '。', '！', '？', '；', ',', ';', '\n', '.', '!', '?', '但',
        ]) {
            let clause = clause.trim().to_lowercase();
            if clause.is_empty() {
                continue;
            }
            let neg = [
                "不要",
                "不用",
                "不必",
                "不再",
                "不允许",
                "不需要",
                "无需",
                "不许",
                "不应",
                "不能",
                "不得",
                "不要再",
                "避免",
                "禁止",
                "取消",
                "去掉",
                "移除",
                "关闭",
                "关掉",
                "拒绝",
                "停止",
                "停用",
                "删除",
                "勿",
                "别",
                "不改",
                "不修改",
                "不编辑",
                "不动",
                "不准",
                "不碰",
                "不增加",
                "不新增",
                "不添加",
                "不向",
                "不对外",
                "不搜索",
                "不变更",
                "不提交",
                "不生成",
                "不实现",
                "不访问",
                "禁用",
                "不写",
                "不修",
                "不联网",
                "不启用",
                "不通知",
                "不检索",
                "不外发",
                "不同步",
                "不发布",
                "不做",
                "不加",
                "不跑",
                "不调用",
                "不使用",
                "不执行",
                "不采样",
                "no ",
                "avoid ",
                "without ",
                "do not ",
                "don't ",
                "never ",
                "disable ",
            ]
            .iter()
            .filter_map(|word| clause.find(word))
            .min();
            if let Some(index) = neg {
                result.denied.push(clause[index..].into());
                if index > 0 {
                    result.wanted.push(clause[..index].into());
                }
            } else {
                result.wanted.push(clause);
            }
        }
        result
    }

    fn has(&self, words: &[&str]) -> bool {
        self.wanted.iter().any(|s| any(s, words))
    }
    fn forbids(&self, words: &[&str]) -> bool {
        self.denied.iter().any(|s| any(s, words))
    }
    fn asks(&self, words: &[&str]) -> bool {
        self.has(words) && !self.forbids(words)
    }
}

impl Plan {
    pub fn for_goal(text: &str) -> Self {
        let request = Request::parse(text);
        let offline = request.denied.iter().any(|clause| {
            clause.match_indices("联网").any(|(i, word)| {
                let rest = clause[i + word.len()..].trim_start();
                !["检索", "搜索", "查找", "查询", "查证"]
                    .iter()
                    .any(|w| rest.starts_with(w))
            })
        });
        let external = !offline
            && !request.forbids(&["外发", "网络访问", "外部服务", "network", "external"])
            && !request.has(&[
                "仅限本地",
                "仅用本地",
                "只用本地",
                "离线完成",
                "offline only",
            ]);
        let public = external
            && request.asks(&[
                "检索",
                "公开搜索",
                "公开资料",
                "联网",
                "网上搜索",
                "搜索网页",
                "搜索公开",
                "查公开",
                "web_search",
                "web search",
                "public sources",
            ]);
        let limitation = if request.has(&[
            "必须委派",
            "必须调用",
            "次调用",
            "次委派",
            "固定次数",
            "每次都委派",
        ]) {
            Some("指令可建议按需委派，无法保证固定次数。必审内容请设置同步检查。")
        } else if request.has(&[
            "定时",
            "每天",
            "自动发布",
            "邮件",
            "飞书",
            "短信",
            "slack",
            "微信",
            "采样",
        ]) {
            Some("本地起草仅添加分工和支持的交付规则。请另行检查采样、定时或其他外部服务要求。")
        } else {
            None
        };
        Self {
            public,
            limitation,
            research: request.asks(&["调研", "研究", "调查", "查证", "核实资料", "research"]),
            citations: public && !request.forbids(&["引用", "核验", "citations"]),
            review: !request.forbids(&["复核", "终审", "review"]),
            handoff: request.asks(&["后续工作流", "提供交接", "offer_handoff"]),
        }
    }

    pub fn name(&self, text: &str, code: bool) -> &'static str {
        if code {
            if text.contains("登录") {
                "登录修复"
            } else if self.research {
                "技术调研与代码交付"
            } else {
                "代码实现与验证"
            }
        } else if text.contains("兼容") {
            "兼容性报告"
        } else if text.contains("发布说明") {
            "发布说明"
        } else if text.contains("周报") {
            "工作周报"
        } else if text.contains("故障分析") && text.contains("登录") {
            "登录故障分析报告"
        } else if self.research {
            "调研报告"
        } else if self.public {
            "公开资料查证与撰写"
        } else if self.review {
            "文档撰写与复核"
        } else {
            "文档撰写"
        }
    }
}
