// contains the subscription which sends portal events and response channels to iced.

use std::any::TypeId;
use std::sync::Mutex;
use std::thread;

use cosmic::cosmic_theme::palette::Srgba;
use cosmic::iced::Subscription;
use futures::{SinkExt, StreamExt, future};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::sync::oneshot;
use zbus::{Connection, fdo, zvariant};

use crate::access::Access;
use crate::file_chooser::FileChooser;
use crate::screencast::ScreenCast;
use crate::screenshot::Screenshot;
use crate::{
    ACCENT_COLOR_KEY, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, CONTRAST_KEY, ColorScheme, Contrast,
    DBUS_NAME, DBUS_PATH, Settings, config, wayland,
};

#[derive(Clone, Debug)]
pub enum Event {
    Access(crate::access::AccessDialogArgs),
    FileChooser(crate::file_chooser::Args),
    Screenshot(crate::screenshot::Args),
    Screencast(crate::screencast_dialog::Args),
    CancelScreencast(zvariant::ObjectPath<'static>),
    Accent(Srgba),
    IsDark(bool),
    HighContrast(bool),
    Config(config::Config),
    Init(tokio::sync::mpsc::Sender<Event>),
    NameLost,
}

pub enum State {
    Init,
    Waiting(Connection, Receiver<Event>),
}

/// What the bus thread hands the UI once the portal owns its name.
pub struct Bus {
    connection: Connection,
    tx: Sender<Event>,
    events: Receiver<Event>,
    name_lost: fdo::NameLostStream,
}

static BUS: Mutex<Option<oneshot::Receiver<Bus>>> = Mutex::new(None);

/// Serves the portal and takes its bus name on a thread of its own, before the UI
/// starts: xdg-desktop-portal waits for each backend in turn when it starts, and
/// apps wait for it. A call that needs the compositor waits for the UI instead.
pub(crate) fn start_bus(wayland_helper: wayland::LateWaylandHelper) {
    let (done, handoff) = oneshot::channel();
    *BUS.lock().unwrap() = Some(handoff);
    thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => return tracing::error!("portal bus runtime: {err}"),
        };
        runtime.block_on(async move {
            match serve(wayland_helper).await {
                Ok(bus) => {
                    _ = done.send(bus);
                    // The connection's tasks run on this runtime.
                    future::pending::<()>().await
                }
                Err(err) => tracing::error!("Failed to serve the portal: {err:?}"),
            }
        });
    });
}

async fn serve(wayland_helper: wayland::LateWaylandHelper) -> anyhow::Result<Bus> {
    let (tx, events) = tokio::sync::mpsc::channel(10);
    let connection = zbus::connection::Builder::session()?
        .serve_at(DBUS_PATH, Access::new(wayland_helper.clone(), tx.clone()))?
        .serve_at(DBUS_PATH, FileChooser::new(tx.clone()))?
        .serve_at(
            DBUS_PATH,
            Screenshot::new(wayland_helper.clone(), tx.clone()),
        )?
        .serve_at(DBUS_PATH, ScreenCast::new(wayland_helper, tx.clone()))?
        .serve_at(DBUS_PATH, Settings::new())?
        .build()
        .await?;

    // Create name lost stream before requesting name
    let dbus = fdo::DBusProxy::new(&connection).await?;
    let name_lost = dbus.receive_name_lost().await?;

    connection.request_name(DBUS_NAME).await?;
    Ok(Bus {
        connection,
        tx,
        events,
        name_lost,
    })
}

pub(crate) fn portal_subscription() -> cosmic::iced::Subscription<Event> {
    struct ConfigSubscription;
    struct PortalSubscription;
    Subscription::batch([
        Subscription::run_with(TypeId::of::<PortalSubscription>(), |_| {
            cosmic::iced::stream::channel(10, |mut output| async move {
                let mut state = State::Init;
                loop {
                    if let Err(err) = process_changes(&mut state, &mut output).await {
                        tracing::debug!("Portal Subscription Error: {:?}", err);
                        future::pending::<()>().await;
                    }
                }
            })
        }),
        cosmic_config::config_subscription(
            TypeId::of::<ConfigSubscription>(),
            config::APP_ID.into(),
            config::CONFIG_VERSION,
        )
        .map(|update| {
            for error in update.errors {
                tracing::warn!("Error updating config: {:?}", error);
            }

            Event::Config(update.config)
        }),
    ])
}

pub(crate) async fn process_changes(
    state: &mut State,
    output: &mut futures::channel::mpsc::Sender<Event>,
) -> anyhow::Result<()> {
    match state {
        State::Init => {
            let handoff = BUS.lock().unwrap().take();
            let bus = handoff
                .ok_or_else(|| anyhow::anyhow!("the portal bus was handed over already"))?
                .await?;
            tokio::spawn(name_lost_task(bus.name_lost, output.clone()));
            _ = output.send(Event::Init(bus.tx)).await;
            *state = State::Waiting(bus.connection, bus.events);
        }
        State::Waiting(conn, rx) => {
            while let Some(event) = rx.recv().await {
                match event {
                    Event::Access(args) => {
                        if let Err(err) = output.send(Event::Access(args)).await {
                            tracing::error!("Error sending access event: {:?}", err);
                        };
                    }
                    Event::FileChooser(args) => {
                        if let Err(err) = output.send(Event::FileChooser(args)).await {
                            tracing::error!("Error sending access event: {:?}", err);
                        };
                    }
                    Event::Screenshot(args) => {
                        if let Err(err) = output.send(Event::Screenshot(args)).await {
                            tracing::error!("Error sending screenshot event: {:?}", err);
                        };
                    }
                    Event::Screencast(args) => {
                        if let Err(err) = output.send(Event::Screencast(args)).await {
                            tracing::error!("Error sending screencast event: {:?}", err);
                        };
                    }
                    Event::CancelScreencast(handle) => {
                        if let Err(err) = output.send(Event::CancelScreencast(handle)).await {
                            tracing::error!("Error sending screencast cancel: {:?}", err);
                        };
                    }
                    Event::Accent(a) => {
                        let object_server = conn.object_server();
                        let iface_ref = object_server.interface::<_, Settings>(DBUS_PATH).await?;
                        let mut iface = iface_ref.get_mut().await;
                        iface.accent = a.into_format();
                        iface
                            .setting_changed(
                                iface_ref.signal_emitter(),
                                APPEARANCE_NAMESPACE,
                                ACCENT_COLOR_KEY,
                                iface.accent_color().into(),
                            )
                            .await?;
                    }
                    Event::IsDark(is_dark) => {
                        let object_server = conn.object_server();
                        let iface_ref = object_server.interface::<_, Settings>(DBUS_PATH).await?;
                        let mut iface = iface_ref.get_mut().await;
                        iface.color_scheme = if is_dark {
                            ColorScheme::PreferDark
                        } else {
                            ColorScheme::PreferLight
                        };
                        iface
                            .setting_changed(
                                iface_ref.signal_emitter(),
                                APPEARANCE_NAMESPACE,
                                COLOR_SCHEME_KEY,
                                zvariant::Value::from(iface.color_scheme as u32),
                            )
                            .await?;
                    }
                    Event::HighContrast(is_high_contrast) => {
                        let object_server = conn.object_server();
                        let iface_ref = object_server.interface::<_, Settings>(DBUS_PATH).await?;
                        let mut iface = iface_ref.get_mut().await;
                        iface.contrast = if is_high_contrast {
                            Contrast::High
                        } else {
                            Contrast::NoPreference
                        };

                        iface
                            .setting_changed(
                                iface_ref.signal_emitter(),
                                APPEARANCE_NAMESPACE,
                                CONTRAST_KEY,
                                zvariant::Value::from(iface.contrast as u32),
                            )
                            .await?;
                    }
                    Event::Config(config) => {
                        if let Err(err) = output.send(Event::Config(config)).await {
                            tracing::error!("Error sending config update: {:?}", err)
                        }
                    }
                    Event::Init(_) => {}
                    Event::NameLost => {}
                }
            }
        }
    };
    Ok(())
}

async fn name_lost_task(
    mut name_lost_stream: fdo::NameLostStream,
    mut output: futures::channel::mpsc::Sender<Event>,
) {
    while let Some(name_lost) = name_lost_stream.next().await {
        let Ok(args) = name_lost.args() else {
            return;
        };
        if args.name == DBUS_NAME {
            let _ = output.send(Event::NameLost).await;
        }
    }
}
