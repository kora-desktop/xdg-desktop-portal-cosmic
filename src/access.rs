#![allow(dead_code, unused_variables)]

use cosmic::iced::keyboard::Key;
use cosmic::iced::keyboard::key::Named;
use cosmic::iced::platform_specific::shell::commands::layer_surface::destroy_layer_surface;
use cosmic::iced::runtime::platform_specific::wayland::layer_surface::{
    IcedOutput, SctkLayerSurfaceSettings,
};
use cosmic::iced::widget::{column, row};
use cosmic::iced::{Alignment, Length, window};
use cosmic::widget::autosize::autosize;
use cosmic::widget::{self, Column, Id, button, dropdown, icon, text};
use std::collections::HashMap;
use tokio::sync::mpsc::Sender;
use zbus::zvariant;

use crate::app::CosmicPortal;
use crate::wayland::LateWaylandHelper;
use crate::widget::keyboard_wrapper::KeyboardWrapper;
use crate::widget::lucide;
use crate::{PortalResponse, fl, subscription};

/// Shown when the requesting app supplies no icon name, or names one the icon
/// theme does not ship. Vendored Lucide glyph rather than an icon-theme name,
/// to match the rest of the shell.
const UNKNOWN_APP_ICON: &[u8] = include_bytes!("../res/icons/lucide/circle-help.svg");

/// The dialog's hero icon slot. An app's own icon fills it, but the Lucide
/// fallback draws at its native size centered inside instead: a 24-viewBox
/// glyph scaled to 64 would render its 1.75 stroke at ~4.7px.
const HERO_ICON_SLOT: u16 = 64;
const LUCIDE_ICON_SIZE: u16 = 24;

//(ID returned with the response, choices (ID, label), label, initial selection or "" meaning the portal should choose)
type AccessDialogChoice = (String, String, Vec<(String, String)>, String);

#[derive(zvariant::DeserializeDict, zvariant::Type, Debug, Clone)]
#[zvariant(signature = "a{sv}")]
pub(crate) struct AccessDialogOptions {
    modal: Option<bool>,
    deny_label: Option<String>,
    grant_label: Option<String>,
    icon: Option<String>,
    choices: Option<Vec<AccessDialogChoice>>,
}

#[derive(zvariant::SerializeDict, zvariant::Type, Debug, Clone)]
#[zvariant(signature = "a{sv}")]
pub struct AccessDialogResult {
    choices: Vec<(String, String)>,
}

pub struct Access {
    wayland_helper: LateWaylandHelper,
    tx: Sender<subscription::Event>,
}

impl Access {
    pub fn new(wayland_helper: LateWaylandHelper, tx: Sender<subscription::Event>) -> Self {
        Self { wayland_helper, tx }
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Access")]
impl Access {
    #[allow(clippy::too_many_arguments)]
    async fn access_dialog(
        &self,
        handle: zvariant::ObjectPath<'_>,
        app_id: &str,
        parent_window: &str,
        title: &str,
        subtitle: &str,
        body: &str,
        options: AccessDialogOptions,
    ) -> PortalResponse<AccessDialogResult> {
        // TODO send event to subscription via channel
        // await response via channel
        tracing::debug!(
            "Access dialog {app_id} {parent_window} {title} {subtitle} {body} {options:?}"
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        // `widget::dialog` needs a slice of labels
        let choice_labels: Vec<Vec<String>> = options
            .choices
            .iter()
            .flatten()
            .map(|(_, _, choices, _)| choices.iter().map(|(_, label)| label.clone()).collect())
            .collect();
        let active_choices = options
            .choices
            .iter()
            .flatten()
            .map(|(id, _, _, initial)| (id.clone(), initial.clone()))
            .filter(|(_, value)| !value.is_empty())
            .collect();
        if let Err(err) = self
            .tx
            .send(subscription::Event::Access(AccessDialogArgs {
                handle: handle.to_owned(),
                app_id: app_id.to_string(),
                parent_window: parent_window.to_string(),
                title: title.to_string(),
                subtitle: subtitle.to_string(),
                body: body.to_string(),
                options,
                active_choices,
                choice_labels,
                tx,
                access_id: window::Id::NONE,
            }))
            .await
        {
            tracing::error!("Failed to send access dialog event, {err}");
        }
        if let Some(res) = rx.recv().await {
            res
        } else {
            PortalResponse::Cancelled::<AccessDialogResult>
        }
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    Allow,
    Cancel,
    Choice(usize, usize),
}

#[derive(Clone, Debug)]
pub(crate) struct AccessDialogArgs {
    pub handle: zvariant::ObjectPath<'static>,
    pub app_id: String,
    pub parent_window: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub options: AccessDialogOptions,
    pub active_choices: HashMap<String, String>,
    pub choice_labels: Vec<Vec<String>>,
    pub tx: Sender<PortalResponse<AccessDialogResult>>,
    pub access_id: window::Id,
}

impl AccessDialogArgs {
    pub(crate) fn get_surface(&mut self) -> cosmic::Task<cosmic::Action<crate::app::Msg>> {
        if self.options.modal.unwrap_or_default() {
            // create a modal surface
            let (id, task) = window::open(modal_window_settings());
            self.access_id = id;
            task.discard()
        } else {
            // create a layer surface
            let id = window::Id::unique();
            self.access_id = id;
            cosmic::surface::surface_task::<crate::app::Msg>(
                cosmic::surface::action::simple_layer_shell::<crate::app::Msg>(
                    Default::default,
                    move || {
                        SctkLayerSurfaceSettings {
                        id,
                        layer: cosmic_client_toolkit::sctk::shell::wlr_layer::Layer::Top,
                        keyboard_interactivity:
                            cosmic_client_toolkit::sctk::shell::wlr_layer::KeyboardInteractivity::OnDemand,
                        input_zone: None,
                        anchor: cosmic_client_toolkit::sctk::shell::wlr_layer::Anchor::empty(),
                        output: IcedOutput::Active,
                        namespace: "access portal".to_string(),
                        ..Default::default()
                    }
                    },
                    None::<fn() -> cosmic::Element<'static, cosmic::Action<crate::app::Msg>>>,
                ),
            )
        }
    }

    pub(crate) fn destroy_surface(&self) -> cosmic::Task<cosmic::Action<crate::app::Msg>> {
        if self.options.modal.unwrap_or_default() {
            window::close(self.access_id)
        } else {
            destroy_layer_surface(self.access_id)
        }
    }
}

/// The dialog draws its own rounded card, so its window asks for no server-side
/// frame, which would put the compositor's window header above it.
fn modal_window_settings() -> window::Settings {
    window::Settings {
        resizable: false,
        decorations: false,
        transparent: true,
        ..Default::default()
    }
}

/// The requested icon, or `None` when no theme ships it.
fn hero_icon(named: icon::Named) -> Option<icon::Handle> {
    let named = named.size(HERO_ICON_SLOT);
    named.clone().path().is_some().then(|| named.handle())
}

pub(crate) fn view(portal: &CosmicPortal) -> cosmic::Element<'_, Msg> {
    let spacing = portal.core.system_theme().cosmic().spacing;
    let Some(args) = portal.access_args.as_ref() else {
        return text("Oops, no access dialog args").into();
    };

    let choices = &args.options.choices.as_deref().unwrap_or(&[]);
    let mut options = Vec::with_capacity(choices.len());
    for (i, ((id, label, choices, initial), choice_labels)) in
        choices.iter().zip(&args.choice_labels).enumerate()
    {
        let label = text(label);
        let active_choice = args
            .active_choices
            .get(id)
            .and_then(|choice_id| choices.iter().position(|(x, _)| x == choice_id));
        let dropdown = dropdown(choice_labels, active_choice, move |j| Msg::Choice(i, j));
        options.push(row![label, dropdown].into());
    }

    let options = Column::with_children(options)
        .spacing(spacing.space_xxs as f32) // space_l
        .align_x(Alignment::Center);

    // The requested icon stays theme-resolved; only the fallback is ours to
    // draw, and it says "unidentified app" rather than the broken-image
    // placeholder `image-missing` implies. `from_name` renders a silent blank
    // when the theme ships no such icon, so resolve the path first and fall
    // through to the vendored glyph on a miss.
    let named = args
        .options
        .icon
        .as_deref()
        .filter(|name| !name.is_empty())
        .and_then(|name| hero_icon(icon::from_name(name)));

    let icon: cosmic::Element<'_, Msg> = match named {
        Some(handle) => icon::icon(handle).size(HERO_ICON_SLOT).into(),
        None => widget::container(lucide::icon(UNKNOWN_APP_ICON, LUCIDE_ICON_SIZE))
            .center(Length::Fixed(f32::from(HERO_ICON_SLOT)))
            .into(),
    };

    let control = column![text(args.body.as_str()), options].spacing(spacing.space_m as f32);

    let cancel_button = button::text(
        args.options
            .deny_label
            .clone()
            .unwrap_or_else(|| fl!("cancel")),
    )
    .on_press(Msg::Cancel);

    let allow_button = button::text(
        args.options
            .grant_label
            .clone()
            .unwrap_or_else(|| fl!("allow")),
    )
    .on_press(Msg::Allow)
    .class(cosmic::theme::Button::Suggested);

    let content = KeyboardWrapper::new(
        widget::dialog()
            .title(&args.title)
            .body(&args.subtitle)
            .control(control)
            .icon(icon)
            .secondary_action(cancel_button)
            .primary_action(allow_button),
        |key, _| match key {
            Key::Named(Named::Enter) => Some(Msg::Allow),
            Key::Named(Named::Escape) => Some(Msg::Cancel),
            _ => None,
        },
    );

    autosize(content, Id::new(args.app_id.clone()))
        .min_width(1.)
        .min_height(1.)
        .into()
}

pub fn update_msg(
    portal: &mut CosmicPortal,
    msg: Msg,
) -> cosmic::Task<cosmic::Action<crate::app::Msg>> {
    match msg {
        Msg::Allow => {
            let args = portal.access_args.take().unwrap();
            let tx = args.tx.clone();
            let choices = args.active_choices.clone().into_iter().collect();
            cosmic::Task::batch([
                cosmic::task::future::<(), ()>(async move {
                    _ = tx
                        .send(PortalResponse::Success(AccessDialogResult { choices }))
                        .await;
                })
                .discard(),
                args.destroy_surface().discard(),
            ])
        }
        Msg::Cancel => {
            let args = portal.access_args.take().unwrap();
            let tx = args.tx.clone();
            cosmic::Task::batch([
                cosmic::task::future::<(), ()>(async move {
                    _ = tx
                        .send(PortalResponse::Cancelled::<AccessDialogResult>)
                        .await;
                })
                .discard(),
                args.destroy_surface().discard(),
            ])
        }
        Msg::Choice(i, j) => {
            let args = portal.access_args.as_mut().unwrap();
            if let Some(choice) = args.options.choices.as_ref().and_then(|x| x.get(i))
                && let Some((option_id, _)) = choice.2.get(j)
            {
                args.active_choices
                    .insert(choice.0.clone(), option_id.clone());
            }
            cosmic::iced::Task::none()
        }
    }
}
pub fn update_args(
    portal: &mut CosmicPortal,
    mut msg: AccessDialogArgs,
) -> cosmic::Task<cosmic::Action<crate::app::Msg>> {
    let mut cmds = Vec::with_capacity(2);
    if let Some(args) = portal.access_args.take() {
        // destroy surface and recreate
        cmds.push(args.destroy_surface());
        // send cancelled response
        cmds.push(
            cosmic::task::future::<(), ()>(async move {
                let _ = args
                    .tx
                    .send(PortalResponse::Cancelled::<AccessDialogResult>)
                    .await;
            })
            .discard(),
        );
    }

    cmds.push(msg.get_surface());
    portal.access_args = Some(msg);
    cosmic::iced::Task::batch(cmds)
}

#[cfg(test)]
mod tests {
    use super::{hero_icon, modal_window_settings};
    use cosmic::widget::icon;

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="56" height="44" fill="teal"/></svg>"#;

    fn lookup(file: &str, name: &str) -> Option<icon::Handle> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(file), SVG).unwrap();
        hero_icon(icon::from_name(name).with_extra_paths(vec![dir.path().to_path_buf()]))
    }

    /// The screenshot portal asks for `applets-screenshooter-symbolic`, and
    /// Kora's theme chain only has Pop's colour `applets-screenshooter`.
    #[test]
    fn colour_fallback_for_a_symbolic_name_keeps_its_colours() {
        let handle = lookup(
            "xdpc-test-screenshooter.svg",
            "xdpc-test-screenshooter-symbolic",
        )
        .expect("falls back to the colour icon");
        assert!(!handle.symbolic);
    }

    #[test]
    fn symbolic_icon_is_tinted() {
        let handle = lookup("xdpc-test-camera-symbolic.svg", "xdpc-test-camera-symbolic")
            .expect("finds the symbolic icon");
        assert!(handle.symbolic);
    }

    #[test]
    fn missing_icon_resolves_to_nothing() {
        assert!(lookup("xdpc-test-other.svg", "xdpc-test-absent-symbolic").is_none());
    }

    /// A server-side frame puts the compositor's window header above the card.
    #[test]
    fn modal_dialog_asks_for_no_server_side_frame() {
        let settings = modal_window_settings();
        assert!(!settings.decorations);
        assert!(!settings.resizable);
    }
}
