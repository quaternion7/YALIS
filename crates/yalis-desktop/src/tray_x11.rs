use super::*;
use gtk::prelude::*;
use std::sync::Arc;
use std::{
    io, thread,
    time::{Duration, Instant},
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{Event, xproto::*},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn atom(conn: &RustConnection, name: &str) -> Result<Atom> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}
pub fn run(
    send: mpsc::SyncSender<Action>,
    ctx: Wake,
    status: Arc<Mutex<Presentation>>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
) -> Result<()> {
    gtk::init()?;
    let (conn, number) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[number];
    let selection = atom(&conn, &format!("_NET_SYSTEM_TRAY_S{number}"))?;
    let owner = conn.get_selection_owner(selection)?.reply()?.owner;
    if owner == NONE {
        return Err(io::Error::other("No XEmbed system tray manager").into());
    }
    let visual = conn
        .get_property(
            false,
            owner,
            atom(&conn, "_NET_SYSTEM_TRAY_VISUAL")?,
            AtomEnum::VISUALID,
            0,
            1,
        )?
        .reply()?
        .value32()
        .and_then(|mut v| v.next())
        .unwrap_or(screen.root_visual);
    let depth = screen
        .allowed_depths
        .iter()
        .find_map(|d| {
            d.visuals
                .iter()
                .any(|v| v.visual_id == visual)
                .then_some(d.depth)
        })
        .ok_or("Tray visual unavailable")?;
    let colormap = conn.generate_id()?;
    conn.create_colormap(ColormapAlloc::NONE, colormap, screen.root, visual)?
        .check()?;
    let icon = conn.generate_id()?;
    let gc = conn.generate_id()?;
    let attributes = CreateWindowAux::new()
        .colormap(colormap)
        .border_pixel(0)
        .override_redirect(1)
        .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::STRUCTURE_NOTIFY);
    let attributes = if depth == 32 {
        attributes.background_pixel(0)
    } else {
        attributes.background_pixmap(1)
    };
    conn.create_window(
        depth,
        icon,
        screen.root,
        0,
        0,
        24,
        24,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &attributes,
    )?
    .check()?;
    conn.create_gc(gc, icon, &CreateGCAux::new())?.check()?;
    conn.change_property8(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"yalis\0Yalis\0",
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &[1, 0, 0, 0, 0, 0, 0, 0, 0],
    )?;
    let info = atom(&conn, "_XEMBED_INFO")?;
    conn.change_property32(PropMode::REPLACE, icon, info, info, &[0, 1])?;
    let opcode = atom(&conn, "_NET_SYSTEM_TRAY_OPCODE")?;
    conn.send_event(
        false,
        owner,
        EventMask::NO_EVENT,
        ClientMessageEvent::new(32, owner, opcode, [CURRENT_TIME, 0, icon, 0, 0]),
    )?;
    let mut menu: Option<gtk::Menu> = None;
    let image = super::icon(0);
    let little = conn.setup().image_byte_order == ImageOrder::LSB_FIRST;
    let pixels: [Vec<u8>; 3] = [0, 1, 2].map(|state| {
        super::icon(state)
            .pixels()
            .flat_map(|p| {
                let [r, g, b, a] = p.0;
                let blend = |c: u8| u32::from(c) * u32::from(a) / 255;
                let value = if depth == 32 {
                    u32::from(a) << 24 | blend(r) << 16 | blend(g) << 8 | blend(b)
                } else {
                    u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
                };
                if little {
                    value.to_le_bytes()
                } else {
                    value.to_be_bytes()
                }
            })
            .collect()
    });
    let mut opaque = Vec::new();
    for y in 0..24 {
        let mut x = 0;
        while x < 24 {
            if image.get_pixel(x, y).0[3] < 128 {
                x += 1;
                continue;
            }
            let start = x;
            x += 1;
            while x < 24 && image.get_pixel(x, y).0[3] >= 128 {
                x += 1;
            }
            opaque.push(Rectangle {
                x: start as i16,
                y: y as i16,
                width: (x - start) as u16,
                height: 1,
            });
        }
    }
    conn.flush()?;
    let mut popup = crate::popup::Popup::new().ok();
    let mut retry_popup = Instant::now();
    let mut last = Presentation::default();
    let mut embedded = false;
    let started = Instant::now();
    let result = (|| -> Result<()> {
        while !stop.load(Ordering::Acquire) {
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
            if let Some(active) = &mut popup
                && active.pump().is_err()
            {
                popup = None;
                retry_popup = Instant::now() + Duration::from_secs(1);
            }
            if popup.is_none() && Instant::now() >= retry_popup {
                popup = crate::popup::Popup::new().ok();
                retry_popup = Instant::now() + Duration::from_secs(1);
            }
            while let Some(event) = conn.poll_for_event()? {
                match event {
                    Event::Expose(e) if e.window == icon => {
                        let size = conn.get_geometry(icon)?.reply()?;
                        conn.clear_area(false, icon, 0, 0, 0, 0)?;
                        if depth != 32 {
                            conn.set_clip_rectangles(
                                ClipOrdering::UNSORTED,
                                gc,
                                (size.width as i16 - 24) / 2,
                                (size.height as i16 - 24) / 2,
                                &opaque,
                            )?;
                        }
                        conn.put_image(
                            ImageFormat::Z_PIXMAP,
                            icon,
                            gc,
                            24,
                            24,
                            (size.width as i16 - 24) / 2,
                            (size.height as i16 - 24) / 2,
                            0,
                            depth,
                            &pixels[status.lock().unwrap().icon_state()],
                        )?;
                    }
                    Event::ReparentNotify(e) if e.window == icon && e.parent != screen.root => {
                        embedded = true;
                        ready.store(true, Ordering::Release);
                    }
                    Event::ButtonPress(e) if e.event == icon => {
                        if e.detail == 3 {
                            if let Some(menu) = &menu {
                                menu.popdown();
                            }
                            let popup = native_menu(&send, &ctx, &status.lock().unwrap());
                            popup.show_all();
                            // ButtonPress implicitly grabs the pointer on this
                            // X connection. GDK uses another connection, so hand
                            // off that grab before GTK opens its native popup.
                            conn.ungrab_pointer(e.time)?.check()?;
                            // This button event belongs to the XEmbed connection,
                            // so GDK has no current trigger event of its own.
                            popup.popup_easy(u32::from(e.detail), e.time);
                            menu = Some(popup);
                        } else {
                            let _ = send.try_send(Action::Open);
                            ctx();
                        }
                    }
                    Event::Error(error) => {
                        return Err(io::Error::other(format!("Tray X11 error: {error:?}")).into());
                    }
                    _ => (),
                }
            }
            let current = status.lock().unwrap().clone();
            if current != last {
                conn.change_property8(
                    PropMode::REPLACE,
                    icon,
                    AtomEnum::WM_NAME,
                    AtomEnum::STRING,
                    current.title.as_bytes(),
                )?;
                if current.icon_state() != last.icon_state() || last.title.is_empty() {
                    conn.clear_area(true, icon, 0, 0, 0, 0)?;
                }
                if current.disconnect != last.disconnect
                    && let Some(menu) = menu.take()
                {
                    menu.popdown();
                }
                last = current;
            }
            if !embedded && started.elapsed() > Duration::from_secs(5) {
                return Err("Tray manager did not embed YALIS".into());
            }
            conn.flush()?;
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    })();
    ready.store(false, Ordering::Release);
    if let Some(menu) = menu {
        menu.popdown();
    }
    conn.destroy_window(icon)?;
    conn.free_gc(gc)?;
    conn.free_colormap(colormap)?;
    conn.flush()?;
    result
}

fn native_menu(send: &mpsc::SyncSender<Action>, ctx: &Wake, status: &Presentation) -> gtk::Menu {
    let menu = gtk::Menu::new();
    menu.set_reserve_toggle_size(false);
    let add = |label: &str, action: Action| {
        let item = gtk::MenuItem::with_label(label);
        let send = send.clone();
        let ctx = ctx.clone();
        item.connect_activate(move |_| {
            let _ = send.try_send(action);
            ctx();
        });
        menu.append(&item);
    };
    add("Open YALIS", Action::Open);
    if let Some(disconnect) = status.disconnect {
        add(
            if disconnect { "Disconnect" } else { "Connect" },
            if disconnect {
                Action::Disconnect
            } else {
                Action::Connect
            },
        );
    }
    menu.append(&gtk::SeparatorMenuItem::new());
    add("Quit tray", Action::Quit);
    menu
}
