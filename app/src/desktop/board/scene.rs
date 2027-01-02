use super::{layout::*, *};
use orbita_app::engine::workflows::Event;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) enum Key {
    Role(String),
    Rule(usize),
    Workflow,
}
impl Key {
    pub fn role(&self) -> Option<&str> {
        if let Self::Role(id) = self {
            Some(id)
        } else {
            None
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Call,
    Hint,
    Wait,
    Filter,
    Message,
    Agent,
    Before,
    After,
    Activate,
    Workflow,
}
impl Kind {
    pub fn event(event: Event) -> Self {
        match event {
            Event::BeforeAgent | Event::AfterAgent => Self::Agent,
            Event::BeforeTool => Self::Before,
            Event::AfterTool => Self::After,
            _ => Self::Workflow,
        }
    }
    pub fn color(self, p: Palette) -> Hsla {
        match self {
            Self::Call | Self::Hint => p.accent,
            Self::Wait | Self::After | Self::Workflow => p.warn,
            Self::Message | Self::Filter => p.muted,
            Self::Agent => p.ink,
            Self::Before | Self::Activate => p.ok,
        }
    }
    pub fn dash(self) -> Option<(f32, f32)> {
        match self {
            Self::Call => Some((7., 5.)),
            Self::Hint => Some((3., 5.)),
            Self::Before | Self::After => Some((3., 4.)),
            Self::Filter => Some((2., 4.)),
            Self::Workflow => Some((8., 4.)),
            _ => None,
        }
    }
}
pub(super) fn event_label(e: Event) -> &'static str {
    match e {
        Event::BeforeWorkflow => "工作流开始前",
        Event::AfterWorkflow => "工作流结束后",
        Event::BeforeAgent => "角色开始前",
        Event::AfterAgent => "角色返回前",
        Event::BeforeTool => "工具执行前",
        Event::AfterTool => "工具执行后",
    }
}
pub(super) fn mode(h: &Hook) -> &'static str {
    crate::desktop::rules::execution_mode(h.asynchronous)
}
pub(super) fn stamp(h: &Hook) -> (&'static str, Kind) {
    if h.handler.starts_with("agent:") {
        ("git-branch", Kind::Activate)
    } else {
        (
            match h.handler.as_str() {
                "sample" if h.event == Event::AfterTool => "zap",
                "sample" => "scan",
                "offer_handoff" => "arrow-right",
                _ => "shield-check",
            },
            Kind::event(h.event),
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Edge {
    pub from: Key,
    pub to: Key,
    pub kind: Kind,
    pub both: bool,
}
impl Edge {
    pub fn touches(&self, id: &Key) -> bool {
        self.from == *id || self.to == *id
    }
}
fn connections(d: &Design, ids: &[String], groups: &[Group]) -> Vec<Edge> {
    let mut edges: Vec<Edge> = vec![];
    for id in ids {
        let waits = d.role(id)["wait_for"].as_array();
        for target in d.related_targets(id) {
            let kind = if waits.is_some_and(|ids| ids.iter().any(|v| v == &target)) {
                Kind::Wait
            } else if d.prefers(id, &target) {
                Kind::Call
            } else {
                Kind::Hint
            };
            if target == *id {
                continue;
            }
            let (from, to) = (Key::Role(id.clone()), Key::Role(target));
            if let Some(other) = edges
                .iter_mut()
                .find(|e| e.from == to && e.to == from && e.kind == kind)
            {
                other.both = true;
            } else {
                edges.push(Edge {
                    from,
                    to,
                    kind,
                    both: false,
                });
            }
        }
    }
    for (i, g) in groups.iter().enumerate() {
        for h in &g.hooks {
            let from = if h.event.global() {
                Key::Workflow
            } else {
                Key::Role(h.role.clone())
            };
            let e = Edge {
                from,
                to: Key::Rule(i),
                kind: Kind::event(h.event),
                both: false,
            };
            if !edges.contains(&e) {
                edges.push(e);
            }
            for id in d
                .hook_filters(h)
                .filter(|id| d.role(id).is_object() && *id != h.role)
            {
                let filter = Edge {
                    from: Key::Role(id.into()),
                    to: Key::Rule(i),
                    kind: Kind::Filter,
                    both: false,
                };
                if !edges.contains(&filter) {
                    edges.push(filter);
                }
            }
            if let Some(id) = d.hook_recipient(h) {
                let message = Edge {
                    from: Key::Rule(i),
                    to: Key::Role(id.into()),
                    kind: Kind::Message,
                    both: false,
                };
                if !edges.contains(&message) {
                    edges.push(message);
                }
            }
            if let Some(id) = h.handler.strip_prefix("agent:") {
                let e = Edge {
                    from: Key::Rule(i),
                    to: Key::Role(id.into()),
                    kind: Kind::Activate,
                    both: false,
                };
                if !edges.contains(&e) {
                    edges.push(e);
                }
            }
        }
    }
    edges
}

#[derive(Clone)]
pub(super) struct Node {
    pub key: Key,
    pub rect: Rect,
    pub title: String,
    pub subtitle: String,
    pub active: bool,
    pub face: Option<usize>,
    pub number: Option<usize>,
    pub stamp: Option<(&'static str, Kind)>,
    pub entry: bool,
    pub self_call: bool,
    pub limit: u8,
    pub detail: String,
    pub can_connect: bool,
}
#[derive(Clone)]
pub(super) struct Scene {
    pub summary: SharedString,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub size: V,
}
impl Scene {
    pub fn new(d: &Design, groups: &[Group], selected: &Key, all: bool) -> Self {
        let ids = d.ids();
        let mut edges = connections(d, &ids, groups);
        if !all {
            let connected: Vec<_> = edges
                .iter()
                .filter(|e| e.touches(selected))
                .flat_map(|e| [e.from.clone(), e.to.clone()])
                .filter(|k| matches!(k, Key::Rule(_)))
                .collect();
            edges.retain(|e| e.touches(selected) || connected.iter().any(|id| e.touches(id)));
        }
        let active = |id: &Key| id == selected || edges.iter().any(|e| e.touches(id));
        let mut keys: Vec<_> = ids
            .iter()
            .cloned()
            .map(Key::Role)
            .filter(|id| id != selected)
            .collect();
        // Keep indirect destinations next to their caller when the entry has
        // several children. A role mentioned by another direct child keeps
        // its place in the original list of delegates.
        if !all {
            let direct = d.references(d.entry());
            for source in &direct {
                if let Some(i) = keys.iter().position(|k| k.role() == Some(source)) {
                    for child in d.references(source).iter().rev() {
                        if direct.contains(child) || child == d.entry() {
                            continue;
                        }
                        if let Some(j) = keys.iter().position(|k| k.role() == Some(child))
                            && j > i + 1
                        {
                            let k = keys.remove(j);
                            keys.insert(i + 1, k);
                        }
                    }
                }
            }
        }
        let roles = keys.len();
        keys.extend(
            (0..groups.len())
                .map(Key::Rule)
                .filter(|id| id != selected && (all || active(id))),
        );
        if active(&Key::Workflow) && selected != &Key::Workflow {
            keys.push(Key::Workflow);
        }
        let others = keys.len() - roles;
        let person = selected.role().is_some();
        let sparse = keys.len() <= 2;
        let (size, mut positions) = if all {
            // Walk from the entry, placing each rule beside its first source.
            keys.push(selected.clone());
            let rank = |key: &Key| {
                ids.iter()
                    .position(|id| Some(id.as_str()) == key.role())
                    .unwrap_or(ids.len())
            };
            keys.sort_by_key(|key| match key {
                Key::Rule(_) => edges
                    .iter()
                    .find(|e| e.to == *key)
                    .map_or(usize::MAX, |e| 2 * rank(&e.from) + 1),
                _ => 2 * rank(key),
            });
            grid(keys.len(), if sparse { 410. } else { 296. })
        } else if sparse {
            // Place the selection opposite its peers so a two-hop path can use
            // direct links without passing through the selected portrait.
            keys.push(selected.clone());
            let slots = match keys.len() {
                1 => vec![V(410., 250.)],
                2 => vec![V(615., 250.), V(205., 250.)],
                _ => vec![V(615., 120.), V(615., 380.), V(205., 250.)],
            };
            (V(820., 500.), slots)
        } else {
            let (size, mut slots) = orbit(roles, others, person);
            if person && roles == 5 && (1..=2).contains(&others) {
                // Keep an activation beside its handler or a shared rule beside its second source.
                let neighbor = edges
                    .iter()
                    .find(|e| e.kind == Kind::Activate && e.to != *selected)
                    .map(|e| (&e.from, &e.to))
                    .or_else(|| {
                        edges
                            .iter()
                            .find(|e| matches!(e.to, Key::Rule(_)) && e.from != *selected)
                            .map(|e| (&e.to, &e.from))
                    });
                if let Some((rule, role)) = neighbor
                    && let Some(j) = keys.iter().position(|k| k == role)
                {
                    let right = slots[j].0 > size.0 * 0.5;
                    if others == 1 && right {
                        slots[roles].0 = size.0 - slots[roles].0;
                    }
                    if others == 2 && keys[roles + usize::from(right)] != *rule {
                        keys.swap(roles, roles + 1);
                    }
                }
            }
            keys.push(selected.clone());
            slots.push(size * 0.5);
            (size, slots)
        };
        let nodes = keys
            .into_iter()
            .zip(positions.drain(..))
            .map(|(key, center)| {
                let main = selected == &key && !all;
                let mut n = Node {
                    active: active(&key),
                    key,
                    rect: Rect {
                        center,
                        size: V::default(),
                    },
                    face: None,
                    number: None,
                    stamp: None,
                    title: String::new(),
                    subtitle: String::new(),
                    self_call: false,
                    entry: false,
                    limit: 0,
                    detail: String::new(),
                    can_connect: false,
                };
                match &n.key {
                    Key::Role(id) => {
                        n.face = Some(d.face(id));
                        n.number = ids.iter().position(|role| role == id).map(|i| i + 1);
                        n.entry = id == d.entry();
                        n.title = d.label(id).to_owned();
                        let targets = d.references(id);
                        n.can_connect = !d.is_web(id);
                        n.self_call = n.can_connect && targets.contains(id);
                        n.limit = d.self_call_limit(id);
                        let mut upstream = Vec::new();
                        let mut downstream = Vec::new();
                        for edge in edges.iter().filter(|e| e.touches(&n.key)) {
                            let outgoing = edge.from == n.key;
                            let other = if outgoing { &edge.to } else { &edge.from };
                            if let Some(peer) = other.role() {
                                if outgoing || edge.both {
                                    downstream.push(d.label(peer));
                                }
                                if !outgoing || edge.both {
                                    upstream.push(d.label(peer));
                                }
                            }
                        }
                        // The empty-description prompt belongs to the editable inspector.
                        // Web roles have a useful built-in summary even without a description.
                        let caption = if d.is_web(id)
                            || d.role(id)["description"]
                                .as_str()
                                .is_some_and(|text| !text.trim().is_empty())
                        {
                            d.caption(id)
                        } else {
                            ""
                        };
                        n.detail = format!("{} · @{id}", n.title);
                        if n.limit > 0 {
                            n.detail
                                .push_str(&format!("\n链内自调用上限 · {} 次", n.limit));
                        }
                        for (label, value) in [
                            ("职责", caption.to_string()),
                            ("上游", upstream.join("、")),
                            ("下游", downstream.join("、")),
                        ] {
                            if !value.is_empty() {
                                n.detail.push_str(&format!("\n{label} · {value}"));
                            }
                        }
                        n.rect.size = if all {
                            V(240., 76.)
                        } else if main {
                            V(224., 158.)
                        } else {
                            V(168., 111.)
                        };
                        let calls = selected
                            .role()
                            .is_some_and(|r| d.references(r).contains(id));
                        let returns = selected
                            .role()
                            .is_some_and(|r| n.can_connect && targets.iter().any(|t| t == r));
                        let preferred = selected.role().is_some_and(|r| d.prefers(r, id));
                        let prefers_selected = selected
                            .role()
                            .is_some_and(|r| n.can_connect && d.prefers(id, r));
                        n.subtitle = if all {
                            if caption.is_empty() {
                                format!("@{id}")
                            } else {
                                caption.into()
                            }
                        } else if main {
                            if n.entry {
                                format!("入口 · @{id}")
                            } else {
                                format!("@{id}")
                            }
                        } else if edges.iter().any(|e| {
                            e.kind == Kind::Wait && e.touches(&n.key) && e.touches(selected)
                        }) {
                            "等待约束".into()
                        } else if calls && !preferred {
                            "提示词引用".into()
                        } else if calls && prefers_selected {
                            "相互推荐".into()
                        } else if calls {
                            "推荐委派".into()
                        } else if edges
                            .iter()
                            .any(|e| e.to == n.key && e.kind == Kind::Activate)
                        {
                            "由 Hook 激活".into()
                        } else if edges
                            .iter()
                            .any(|e| e.to == n.key && e.kind == Kind::Message)
                        {
                            "接收消息".into()
                        } else if edges
                            .iter()
                            .any(|e| e.from == n.key && e.kind == Kind::Filter)
                        {
                            "目标筛选".into()
                        } else if edges
                            .iter()
                            .any(|e| e.from == n.key && matches!(e.to, Key::Rule(_)))
                        {
                            "触发来源".into()
                        } else if prefers_selected {
                            "推荐当前角色".into()
                        } else if returns {
                            "引用当前角色".into()
                        } else {
                            "未关联".into()
                        };
                    }
                    Key::Rule(i) => {
                        let g = &groups[*i];
                        n.title = g.name.clone();
                        n.rect.size = if main {
                            V(232., 116.)
                        } else if all {
                            V(240., 68.)
                        } else {
                            V(218., 74.)
                        };
                        if let Some(h) = g.hooks.first() {
                            n.stamp = Some(if target(d, h).is_some() && h.handler == "sample" {
                                ("shield-check", Kind::event(h.event))
                            } else {
                                stamp(h)
                            });
                            let trigger = if g.hooks.len() > 1 {
                                format!("{} 个来源", g.hooks.len())
                            } else if target(d, h).is_some() && h.event == Event::BeforeTool {
                                "委派前".into()
                            } else if h.event == Event::AfterTool && h.tool == "edit" {
                                "编辑后".into()
                            } else {
                                event_label(h.event).to_owned()
                            };
                            n.subtitle = format!("{trigger} · {}", mode(h));
                        }
                    }
                    Key::Workflow => {
                        n.title = "整个工作流".into();
                        n.rect.size = V(158., 48.);
                        n.stamp = Some(("layers", Kind::Workflow));
                    }
                }
                // The focused orbit has wider lanes than the overview. Use that space
                // for portraits and labels, including in hit tests and edge routing.
                if !all {
                    n.rect.size = n.rect.size * 1.15;
                }
                if sparse {
                    n.rect.size.0 = match n.key {
                        Key::Role(_) if main || all => 312.,
                        Key::Role(_) => 276.,
                        Key::Rule(_) => 360.,
                        Key::Workflow => n.rect.size.0,
                    };
                }
                if n.detail.is_empty() {
                    n.detail = format!("{} · {}", n.title, n.subtitle);
                }
                n
            })
            .collect();
        Self {
            nodes,
            edges,
            size,
            summary: format!("关系画布 · {} 个角色 · {} 个 Hook", ids.len(), groups.len()).into(),
        }
    }
}
