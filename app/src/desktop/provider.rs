use super::*;
use crate::model::editing::Command as Edit;
use orbita_app::engine::provider::bundled_pi;

impl Desktop {
    pub(crate) fn provider_controls(&self, cx: &Context<Self>) -> Div {
        let p = self.palette;
        let mut body = group();
        let mut actions = row().flex_none().flex_wrap().gap(px(8.)).child(
            if p.experimental {
                row().child(ink::chapter("默认 Pi 配置", p))
            } else {
                label("默认 Pi 配置", BODY, p.ink).font_weight(FontWeight::SEMIBOLD)
            }
            .flex_1()
            .min_w(rems(7.)),
        );
        if let Some(pi) = bundled_pi() {
            let location = pi.display().to_string();
            actions = actions.child(
                button("provider-login", "在终端打开 Pi", p, false)
                    .tooltip(thread_tooltip(location))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let opened = std::process::Command::new("/usr/bin/open")
                            .args(["-a", "Terminal"])
                            .arg(&pi)
                            .status()
                            .is_ok_and(|s| s.success());
                        this.model.editing.provider_status = if opened {
                            "在 Pi 中用 /login 登录，完成后返回这里重新检测。".into()
                        } else {
                            format!("无法打开终端，请在终端运行 {}", pi.display())
                        };
                        cx.notify();
                    })),
            );
        }
        if self.model.busy().is_none() {
            actions = actions.child(command(
                p,
                "provider-discover",
                "检测模型",
                false,
                Action::Editing(Edit::Discover),
                cx,
            ));
        }
        let status = &self.model.editing.provider_status;
        body = body.child(actions).child(label(
            "在 Pi 输入 /login 添加订阅或 API 密钥。用 /model 和 /thinking 选择模型和思考强度，分别按 Ctrl+S 保存默认值。",
            12.,
            p.muted,
        ));
        if !status.is_empty() {
            body = body.child(label(status.clone(), BODY, p.ink));
        }
        if let Some(catalog) = &self.model.editing.catalog {
            let rows = catalog.iter().map(|(id, levels)| {
                let effort = if levels.is_empty() || levels == &["off"] {
                    "不可调节思考强度".into()
                } else {
                    levels.join(" / ")
                };
                row()
                    .flex_none()
                    .gap(px(10.))
                    .items_start()
                    .py(px(4.))
                    .child(label(id.clone(), CAPTION, p.ink).flex_1().min_w_0())
                    .child(
                        label(effort, CAPTION, p.muted)
                            .w(relative(0.45))
                            .text_right(),
                    )
            });
            body = body.child(
                col()
                    .id("provider-capabilities")
                    .max_h(rems(8.))
                    .bg(p.well)
                    .rounded(px(FIELD_RADIUS))
                    .when(p.experimental, |s| {
                        s.rounded_none().border_l_4().border_color(p.accent_fill)
                    })
                    .px(px(10.))
                    .py(px(4.))
                    .flex_none()
                    .overflow_y_scroll()
                    .children(rows),
            );
        }
        body
    }
}
