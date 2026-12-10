use super::super::components::SectionCard;
use super::super::*;
use super::muted;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};
use kt_core::agent_skill::{
    AgentSkillStatus, CliInstallStatus, inspect_agent_skills_in, inspect_cli_status_in,
    install_agent_skills_in, sync_installed_agent_skills_in, uninstall_agent_skills_in,
};

impl KindleThing {
    pub(in crate::app) fn agent_skill_home(&self) -> Option<PathBuf> {
        #[cfg(feature = "fake-ui")]
        {
            Some(self.root.join("home"))
        }
        #[cfg(not(feature = "fake-ui"))]
        {
            kt_core::agent_skill::user_home_dir().ok()
        }
    }

    pub(in crate::app) fn sync_agent_skills_on_launch(&mut self) {
        if let Some(home) = self.agent_skill_home() {
            let _ = sync_installed_agent_skills_in(&home);
            self.agent_skill_status = inspect_agent_skills_in(&home);
            self.cli_install_status = inspect_cli_status_in(&home);
        } else {
            self.agent_skill_status = AgentSkillStatus::default();
            self.cli_install_status = CliInstallStatus::default();
        }
    }

    pub(in crate::app) fn refresh_agent_cli_status(&mut self) {
        if let Some(home) = self.agent_skill_home() {
            self.agent_skill_status = inspect_agent_skills_in(&home);
            self.cli_install_status = inspect_cli_status_in(&home);
        }
    }

    fn install_global_agent_skill(&mut self, cx: &mut Context<Self>) {
        let Some(home) = self.agent_skill_home() else {
            self.agent_cli_feedback =
                Some("Couldn't determine your home directory to install the agent skill.".into());
            cx.notify();
            return;
        };
        match install_agent_skills_in(&home) {
            Ok(_) => {
                self.agent_skill_status = inspect_agent_skills_in(&home);
                self.agent_cli_feedback = Some(
                    "Installed kindle-thing-cli skill to ~/.agents/skills/ and ~/.claude/skills/."
                        .into(),
                );
            }
            Err(err) => {
                self.agent_cli_feedback = Some(format!("Couldn't install agent skill: {err:#}"));
            }
        }
        cx.notify();
    }

    fn remove_global_agent_skill(&mut self, cx: &mut Context<Self>) {
        let Some(home) = self.agent_skill_home() else {
            return;
        };
        match uninstall_agent_skills_in(&home) {
            Ok(_) => {
                self.agent_skill_status = inspect_agent_skills_in(&home);
                self.agent_cli_feedback = Some(
                    "Removed kindle-thing-cli skill from ~/.agents/skills/ and ~/.claude/skills/."
                        .into(),
                );
            }
            Err(err) => {
                self.agent_cli_feedback = Some(format!("Couldn't remove agent skill: {err:#}"));
            }
        }
        cx.notify();
    }

    #[cfg(unix)]
    fn install_bundled_cli_link(&mut self, cx: &mut Context<Self>) {
        let Some(home) = self.agent_skill_home() else {
            self.agent_cli_feedback = Some("Couldn't determine your home directory.".into());
            cx.notify();
            return;
        };
        let Some(target) = self.cli_install_status.bundled_path.clone() else {
            self.agent_cli_feedback =
                Some("No bundled `kt` CLI binary found next to Kindle Thing.".into());
            cx.notify();
            return;
        };
        #[cfg(feature = "fake-ui")]
        let include_usr_local = false;
        #[cfg(not(feature = "fake-ui"))]
        let include_usr_local = true;

        match kt_core::agent_skill::install_cli_link_in(&home, &target, include_usr_local) {
            Ok(outcome) => {
                self.cli_install_status = inspect_cli_status_in(&home);
                self.agent_cli_feedback = Some(if outcome.in_path {
                    format!("Installed `kt` command at {}.", outcome.link_path.display())
                } else {
                    format!(
                        "Linked `kt` at {} — add ~/.local/bin to your shell PATH to run `kt` anywhere.",
                        outcome.link_path.display()
                    )
                });
            }
            Err(err) => {
                self.agent_cli_feedback = Some(format!("Couldn't install `kt` command: {err:#}"));
            }
        }
        cx.notify();
    }

    #[cfg(unix)]
    fn remove_bundled_cli_link(&mut self, cx: &mut Context<Self>) {
        let Some(home) = self.agent_skill_home() else {
            return;
        };
        #[cfg(feature = "fake-ui")]
        let include_usr_local = false;
        #[cfg(not(feature = "fake-ui"))]
        let include_usr_local = true;

        match kt_core::agent_skill::uninstall_cli_link_in(&home, include_usr_local) {
            Ok(Some(removed)) => {
                self.cli_install_status = inspect_cli_status_in(&home);
                self.agent_cli_feedback = Some(format!("Unlinked {}.", removed.display()));
            }
            Ok(None) => {
                self.cli_install_status = inspect_cli_status_in(&home);
            }
            Err(err) => {
                self.agent_cli_feedback = Some(format!("Couldn't unlink `kt`: {err:#}"));
            }
        }
        cx.notify();
    }

    fn copy_agent_cli_snippet(&mut self, snippet: String, label: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(snippet));
        self.agent_cli_feedback = Some(format!("Copied {label} to clipboard."));
        cx.notify();
    }

    pub(super) fn settings_agent_cli_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let skill = &self.agent_skill_status;
        let cli = &self.cli_install_status;

        let skill_badge: Option<(&'static str, Hsla)> = if skill.all_current() {
            Some(("Already installed", colors.success))
        } else if skill.any_outdated() {
            Some(("Update available", colors.warning))
        } else {
            None
        };
        let skill_subtitle = if skill.all_current() {
            "Installed globally in ~/.agents/skills/kindle-thing-cli and ~/.claude/skills/kindle-thing-cli · auto-updates when Kindle Thing updates."
        } else if skill.any_outdated() {
            "An updated kindle-thing-cli skill is available. Update both ~/.agents/skills/ and ~/.claude/skills/."
        } else if skill.any_installed() {
            "Installed in one folder only. Click Update skill to sync both ~/.agents/skills/ and ~/.claude/skills/."
        } else {
            "Install the kindle-thing-cli skill globally to ~/.agents/skills/ and ~/.claude/skills/ so AI agents can manage books, comics, and your Kindle via kt."
        };

        let skill_primary_label = if skill.all_current() {
            "Reinstall"
        } else if skill.any_installed() {
            "Update skill"
        } else {
            "Install skill"
        };
        let skill_primary_btn: AnyElement = if skill.all_current() {
            Button::new("settings-agent-skill-install")
                .outline()
                .small()
                .icon(I::RotateCw)
                .label(skill_primary_label)
                .on_click(cx.listener(|this, _, _, cx| this.install_global_agent_skill(cx)))
                .into_any_element()
        } else {
            Button::new("settings-agent-skill-install")
                .primary()
                .small()
                .icon(I::Sparkles)
                .label(skill_primary_label)
                .on_click(cx.listener(|this, _, _, cx| this.install_global_agent_skill(cx)))
                .into_any_element()
        };

        let cli_badge: Option<(&'static str, Hsla)> = if cli.on_path {
            Some(("Already installed", colors.success))
        } else if cli.needs_shell_path_export {
            Some(("Add to PATH", colors.warning))
        } else {
            None
        };
        let cli_subtitle = if cli.on_path && cli.points_to_bundled {
            let loc = cli
                .path_binary
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "PATH".to_owned());
            format!("Available on PATH ({loc}) · updates automatically with Kindle Thing.")
        } else if cli.needs_shell_path_export {
            let loc = cli
                .linked_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.local/bin/kt".to_owned());
            format!("Linked at {loc} — add ~/.local/bin to your shell PATH to run `kt` anywhere.")
        } else if let Some(path_bin) = &cli.path_binary {
            format!("Found on PATH ({}).", path_bin.display())
        } else if let Some(bundled) = &cli.bundled_path {
            #[cfg(windows)]
            {
                format!(
                    "Bundled at {}. Restart your terminal after installing if `kt` is not on PATH yet.",
                    bundled.display()
                )
            }
            #[cfg(not(windows))]
            {
                format!(
                    "Bundled at {}. Link it into PATH so terminals and AI agents can invoke `kt` directly.",
                    bundled.display()
                )
            }
        } else {
            "CLI binary `kt` is packaged in release builds (in dev, run `cargo build -p kt-cli`)."
                .to_owned()
        };

        let mut cli_actions: Vec<AnyElement> = Vec::new();
        #[cfg(unix)]
        {
            if cli.bundled_path.is_some() && !cli.points_to_bundled && cli.linked_path.is_none() {
                cli_actions.push(
                    Button::new("settings-cli-install-link")
                        .outline()
                        .small()
                        .icon(I::Command)
                        .label("Install `kt` to PATH")
                        .on_click(cx.listener(|this, _, _, cx| this.install_bundled_cli_link(cx)))
                        .into_any_element(),
                );
            }
            if cli.needs_shell_path_export {
                cli_actions.push(
                    Button::new("settings-cli-copy-path-export")
                        .outline()
                        .small()
                        .icon(I::Copy)
                        .label("Copy PATH export")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.copy_agent_cli_snippet(
                                "export PATH=\"$HOME/.local/bin:$PATH\"".into(),
                                "PATH export command",
                                cx,
                            );
                        }))
                        .into_any_element(),
                );
            }
            if cli.linked_path.is_some() {
                cli_actions.push(
                    Button::new("settings-cli-unlink")
                        .outline()
                        .small()
                        .label("Unlink")
                        .on_click(cx.listener(|this, _, _, cx| this.remove_bundled_cli_link(cx)))
                        .into_any_element(),
                );
            }
        }
        if cli_actions.is_empty()
            && let Some(path) = cli.path_binary.as_ref().or(cli.bundled_path.as_ref())
        {
            let copy_val = path.display().to_string();
            cli_actions.push(
                Button::new("settings-cli-copy-path")
                    .outline()
                    .small()
                    .icon(I::Copy)
                    .label("Copy path")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_agent_cli_snippet(copy_val.clone(), "`kt` path", cx);
                    }))
                    .into_any_element(),
            );
        }

        SectionCard::new(
            "CLI & AI agents",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child("Global AI agent skill"),
                                        )
                                        .when_some(skill_badge, |row, (label, accent)| {
                                            row.child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(accent.opacity(0.14))
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(accent)
                                                    .child(label),
                                            )
                                        }),
                                )
                                .child(muted(skill_subtitle, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(skill_primary_btn)
                                .when(skill.any_installed(), |row| {
                                    row.child(
                                        Button::new("settings-agent-skill-remove")
                                            .outline()
                                            .small()
                                            .label("Remove")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.remove_global_agent_skill(cx);
                                            })),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3p5()
                        .when(self.agent_cli_feedback.is_some(), |row| {
                            row.border_b_1().border_color(colors.border)
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child("Command-line tool (kt)"),
                                        )
                                        .when_some(cli_badge, |row, (label, accent)| {
                                            row.child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_full()
                                                    .bg(accent.opacity(0.14))
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(accent)
                                                    .child(label),
                                            )
                                        }),
                                )
                                .child(muted(cli_subtitle, cx)),
                        )
                        .when(!cli_actions.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .children(cli_actions),
                            )
                        }),
                )
                .when_some(self.agent_cli_feedback.as_ref(), |card, msg| {
                    card.child(
                        div()
                            .w_full()
                            .px_4()
                            .py_2p5()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(msg.clone()),
                    )
                }),
        )
        .into_any_element()
    }
}
