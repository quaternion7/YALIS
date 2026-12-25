use serde_json::json;
use std::{
    error::Error,
    io, thread,
    time::{Duration, Instant},
};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{Event, xproto::*},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn atom(conn: &RustConnection, name: &str) -> Result<Atom> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}
fn property(conn: &RustConnection, window: Window, name: Atom, kind: Atom) -> Result<Vec<u8>> {
    Ok(conn
        .get_property(false, window, name, kind, 0, 128)?
        .reply()?
        .value)
}

pub fn run(embed: bool) -> Result<()> {
    if std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind != "x11") {
        return Err(io::Error::other("An X11 session is required").into());
    }
    let (conn, screen_number) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen_number];
    let selection = atom(&conn, &format!("_NET_SYSTEM_TRAY_S{screen_number}"))?;
    let owner = conn.get_selection_owner(selection)?.reply()?.owner;
    let class = if owner != NONE {
        String::from_utf8_lossy(&property(
            &conn,
            owner,
            AtomEnum::WM_CLASS.into(),
            AtomEnum::STRING.into(),
        )?)
        .replace('\0', " ")
    } else {
        String::new()
    };
    let name = if owner != NONE {
        String::from_utf8_lossy(&property(
            &conn,
            owner,
            AtomEnum::WM_NAME.into(),
            AtomEnum::STRING.into(),
        )?)
        .into_owned()
    } else {
        String::new()
    };
    if !embed {
        println!(
            "{}",
            json!({"kind":"x11_tray_inspection","screen":screen_number,"manager":owner,"manager_class":class.trim(),"manager_name":name,"xembed_manager_available":owner!=NONE,"creates_window":false,"injects_input":false})
        );
        return Ok(());
    }
    if owner == NONE {
        return Err(io::Error::other("No XEmbed tray manager on this screen").into());
    }
    let before = conn.get_input_focus()?.reply()?.focus;
    let tray_visual = atom(&conn, "_NET_SYSTEM_TRAY_VISUAL")?;
    let visual = conn
        .get_property(false, owner, tray_visual, AtomEnum::VISUALID, 0, 1)?
        .reply()?
        .value32()
        .and_then(|mut values| values.next())
        .unwrap_or(screen.root_visual);
    let depth = screen
        .allowed_depths
        .iter()
        .find_map(|depth| {
            depth
                .visuals
                .iter()
                .any(|v| v.visual_id == visual)
                .then_some(depth.depth)
        })
        .ok_or_else(|| io::Error::other("Unsupported tray visual"))?;
    let colormap = conn.generate_id()?;
    conn.create_colormap(ColormapAlloc::NONE, colormap, screen.root, visual)?
        .check()?;
    let icon = conn.generate_id()?;
    let gc = conn.generate_id()?;
    let alpha = if depth == 32 { 0xff000000 } else { 0 };
    conn.create_window(
        if visual == screen.root_visual {
            COPY_DEPTH_FROM_PARENT
        } else {
            depth
        },
        icon,
        screen.root,
        0,
        0,
        24,
        24,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &CreateWindowAux::new()
            .colormap(colormap)
            .background_pixel(alpha | 0x20202a)
            .border_pixel(0)
            .override_redirect(1)
            .event_mask(EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY),
    )?
    .check()?;
    conn.create_gc(
        gc,
        icon,
        &CreateGCAux::new()
            .foreground(alpha | 0x78a9ff)
            .line_width(2),
    )?
    .check()?;
    conn.change_property8(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"YALIS tray proof",
    )?
    .check()?;
    // Never ask for keyboard focus, grabs, or synthesized keyboard/mouse events.
    conn.change_property32(
        PropMode::REPLACE,
        icon,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &[1, 0, 0, 0, 0, 0, 0, 0, 0],
    )?
    .check()?;
    let xembed_info = atom(&conn, "_XEMBED_INFO")?;
    let xembed = atom(&conn, "_XEMBED")?;
    conn.change_property32(PropMode::REPLACE, icon, xembed_info, xembed_info, &[0, 1])?
        .check()?;
    let opcode = atom(&conn, "_NET_SYSTEM_TRAY_OPCODE")?;
    conn.send_event(
        false,
        owner,
        EventMask::NO_EVENT,
        ClientMessageEvent::new(32, owner, opcode, [CURRENT_TIME, 0, icon, 0, 0]),
    )?
    .check()?;
    conn.flush()?;
    let started = Instant::now();
    let mut embedder = None;
    let mut repaints = 0;
    let result = (|| -> Result<_> {
        while started.elapsed() < Duration::from_secs(5) {
            while let Some(event) = conn.poll_for_event()? {
                match event {
                    Event::ClientMessage(event)
                        if event.window == icon && event.type_ == xembed && event.format == 32 =>
                    {
                        let data = event.data.as_data32();
                        if data[1] == 0 {
                            embedder = Some(data[3]);
                        }
                    }
                    Event::Expose(event) if event.window == icon => {
                        let size = conn.get_geometry(icon)?.reply()?;
                        let x = size.width as i16 / 2;
                        let y = size.height as i16 / 2;
                        conn.poly_line(
                            CoordMode::ORIGIN,
                            icon,
                            gc,
                            &[
                                Point { x: x - 5, y: y - 6 },
                                Point { x, y },
                                Point { x: x + 5, y: y - 6 },
                            ],
                        )?;
                        conn.poly_line(
                            CoordMode::ORIGIN,
                            icon,
                            gc,
                            &[Point { x, y }, Point { x, y: y + 6 }],
                        )?;
                        conn.flush()?;
                        repaints += 1;
                    }
                    Event::Error(error) => {
                        return Err(
                            io::Error::other(format!("X11 protocol error: {error:?}")).into()
                        );
                    }
                    _ => (),
                }
            }
            let parent = conn.query_tree(icon)?.reply()?.parent;
            let attributes = conn.get_window_attributes(icon)?.reply()?;
            let size = conn.get_geometry(icon)?.reply()?;
            if embedder == Some(parent)
                && parent != screen.root
                && attributes.map_state == MapState::VIEWABLE
                && repaints > 0
            {
                let after = conn.get_input_focus()?.reply()?.focus;
                if before != after {
                    return Err(io::Error::other("Focus changed during tray proof").into());
                }
                return Ok(
                    json!({"kind":"x11_tray_embed_proof","manager":owner,"manager_class":class.trim(),"manager_name":name,"icon":icon,"embedder":parent,"width":size.width,"height":size.height,"xembed_notified":true,"viewable":true,"repaints":repaints,"focus_unchanged":true,"injects_input":false,"elapsed_ms":started.elapsed().as_millis(),"functional_menu_accepted":false}),
                );
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Tray did not acknowledge and display the icon",
        )
        .into())
    })();
    conn.destroy_window(icon)?.check()?;
    conn.free_gc(gc)?.check()?;
    conn.free_colormap(colormap)?.check()?;
    conn.flush()?;
    println!("{}", result?);
    Ok(())
}
