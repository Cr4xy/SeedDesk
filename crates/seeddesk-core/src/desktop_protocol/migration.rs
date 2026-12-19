use super::*;
use anyhow::ensure;

use super::{
    desktop_tools::validate_layer_surface_migration,
    session::validate_application_session_control,
    validate_composition,
    window::{rectangle_reaches, validate_inlay_migration},
    Composition,
};

pub fn validate_migration(before: &DesktopState, after: &DesktopState) -> Result<()> {
    after
        .appearance
        .gpu_scene
        .validate(&after.windows, &after.outputs)?;
    after
        .appearance
        .gpu_scene
        .validate_texture_budget(&after.outputs, &after.displays)?;
    // Unchanged compositions omit solids and rasters to reference retained art for GPU insertion
    // points, presentation ranges, and budgets; composition checks still reject changed art under a
    // held ID.
    let scene_unchanged = after.scene_id == before.scene_id
        && after.scene.is_empty()
        && after.scene_rasters.is_empty();
    let capture_scene_unchanged = after.capture_scene_id == before.capture_scene_id
        && after.capture_scene.is_empty()
        && after.capture_scene_rasters.is_empty();
    let background_unchanged = after.background_id == before.background_id
        && after.background.is_empty()
        && after.background_rasters.is_empty();
    let (scene, scene_rasters) = if scene_unchanged {
        (&before.scene[..], &before.scene_rasters[..])
    } else {
        (&after.scene[..], &after.scene_rasters[..])
    };
    let (capture_scene, capture_scene_rasters) = if capture_scene_unchanged {
        (&before.capture_scene[..], &before.capture_scene_rasters[..])
    } else {
        (&after.capture_scene[..], &after.capture_scene_rasters[..])
    };
    let (background, background_rasters) = if background_unchanged {
        (&before.background[..], &before.background_rasters[..])
    } else {
        (&after.background[..], &after.background_rasters[..])
    };
    let decorations = &after.appearance.gpu_scene.scene_decorations;
    ensure!(decorations.len() <= 16, "too many shell decoration ranges");
    let mut previous = 0;
    for range in decorations {
        let [start, end] = range.map(|i| i as usize);
        ensure!(
            previous <= start
                && start < end
                && end <= scene.len()
                && !scene[start..end].iter().any(|solid| solid.pointer_opaque),
            "invalid or interactive shell decoration at {start}..{end}"
        );
        previous = end;
    }
    validate_scene_boxes(&after.appearance.gpu_scene.scene_boxes, scene.len())?;
    validate_scene_boxes(
        &after.appearance.gpu_scene.capture_boxes,
        capture_scene.len(),
    )?;
    validate_scene_backdrops(&after.appearance.gpu_scene.scene_backdrops, scene.len())?;
    validate_scene_backdrops(
        &after.appearance.gpu_scene.capture_backdrops,
        capture_scene.len(),
    )?;
    validate_scene_presentations(
        &after.appearance.gpu_scene.scene_presentations,
        &after.appearance.gpu_scene.scene_backdrops,
        scene.len(),
    )?;
    validate_scene_presentations(
        &after.appearance.gpu_scene.capture_presentations,
        &after.appearance.gpu_scene.capture_backdrops,
        capture_scene.len(),
    )?;
    validate_prepared_executables(&before.prepared_executables)?;
    validate_prepared_executables(&after.prepared_executables)?;
    if before.prepared_executables != after.prepared_executables {
        bail!("a desktop generation may not edit broker-owned executable custody");
    }
    if let Some(unavailable) = &before.background_work_unavailable {
        unavailable.validate()?;
    }
    if let Some(unavailable) = &after.background_work_unavailable {
        unavailable.validate()?;
    }
    if before.background_work_unavailable != after.background_work_unavailable {
        bail!("a desktop generation may not edit broker-owned background work availability");
    }
    if before.remote_input != after.remote_input {
        bail!("a desktop generation may not edit broker-owned window input sessions");
    }
    if before.schema != DESKTOP_STATE_SCHEMA || after.schema != DESKTOP_STATE_SCHEMA {
        bail!("desktop state schema does not match broker schema {DESKTOP_STATE_SCHEMA}");
    }
    if before.repository_catalog_id != after.repository_catalog_id {
        bail!("a desktop generation may not replace the broker-owned repository app catalog");
    }
    validate_power_state(&after.power)?;
    if after.appearance.lock_screen && after.appearance.scene_plane != ScenePlane::Exclusive {
        bail!("a lock screen stands on the exclusive scene plane");
    }
    if before.power.lock_required
        && (after.appearance.scene_plane != ScenePlane::Exclusive || after.focused_window.is_some())
    {
        bail!("session protection requires an exclusive scene without application focus");
    }
    if before.power != after.power {
        bail!("a desktop generation may not edit broker-owned power observations");
    }
    if before.active_drag != after.active_drag {
        bail!("a desktop generation may not edit the broker-owned active drag");
    }
    if after.active_drag.is_some_and(|drag| drag.id.0 == 0) {
        bail!("an active drag must have a nonzero broker identity");
    }
    if before.activity != after.activity {
        bail!("a desktop generation may not edit broker-owned physical activity");
    }
    if before.keyboard != after.keyboard {
        bail!("a desktop generation may not edit broker-owned keyboard observations");
    }
    if before.theme_access != after.theme_access {
        bail!("a desktop generation may not edit broker-owned theme permissions");
    }
    if before.target_geometry != after.target_geometry {
        bail!("a desktop generation may not edit broker-owned current-target geometry");
    }
    if let Some(anchor) = after.appearance.zoom_anchor {
        let fits = anchor.width > 0
            && anchor.height > 0
            && after.outputs.iter().any(|output| {
                anchor.x >= output.x
                    && anchor.y >= output.y
                    && i64::from(anchor.x) + i64::from(anchor.width)
                        <= i64::from(output.x) + i64::from(output.width)
                    && i64::from(anchor.y) + i64::from(anchor.height)
                        <= i64::from(output.y) + i64::from(output.height)
            });
        if !fits {
            bail!("a magnifier anchor must fit one actual output");
        }
    }
    if let Some(target) = after.input_routing.keyboard_target {
        target.validate()?;
    }
    if before.input_routing != after.input_routing {
        bail!("a desktop generation may not edit broker-owned input routing");
    }
    if before.keyboard_delivery_state != after.keyboard_delivery_state {
        bail!("a desktop generation may not edit broker-owned keyboard delivery facts");
    }
    validate_keyboard_delivery(after)?;
    validate_idle_inhibitors(&after.idle_inhibitors)?;
    if before.idle_inhibitors != after.idle_inhibitors {
        bail!("a desktop generation may not edit broker-owned application idle inhibitors");
    }
    if before.outputs != after.outputs {
        bail!("a desktop generation may not invent or remove broker-owned outputs");
    }
    if before.display_change != after.display_change {
        bail!("a desktop generation may not edit the broker-owned display transaction");
    }
    if before.displays != after.displays || before.disabled_displays != after.disabled_displays {
        bail!("a desktop generation may not edit the broker-owned display inventory");
    }
    if after.displays.len() != after.outputs.len() {
        bail!("every desktop output must describe exactly one broker-owned display");
    }
    let mut connectors = BTreeSet::new();
    for display in after.displays.iter().chain(&after.disabled_displays) {
        ensure!(
            connectors.insert(&display.name),
            "display inventories must have unique, disjoint connector identities"
        );
    }
    for display in &after.disabled_displays {
        ensure!(
            !display.primary && display.mirror_of.is_none(),
            "a disabled display cannot own a workspace or be primary"
        );
    }
    // Capture streams are broker-owned (started/stopped only via actions); letting a generation
    // edit this list could display a nonexistent recording or hide an active one.
    if before.captures != after.captures {
        bail!("a desktop generation may not invent or remove broker-owned capture streams");
    }
    validate_clipboard_history(&after.clipboard_history)?;
    if before.clipboard_history != after.clipboard_history {
        bail!("a desktop generation may not edit the broker-owned clipboard history");
    }
    validate_service_socket_leases(&before.service_sockets)?;
    validate_service_socket_leases(&after.service_sockets)?;
    if before.service_sockets != after.service_sockets {
        bail!("a desktop generation may not edit broker-owned service socket leases");
    }
    validate_application_session_control(&before.application_session_control)?;
    validate_application_session_control(&after.application_session_control)?;
    if before.application_session_control != after.application_session_control {
        bail!("a desktop generation may not edit broker-owned application session control");
    }
    // Only a change costs anything to check, and only a change is ever written
    // to the durable store. A generation that keeps handing back the value it
    // was given pays nothing for the bound.
    if before.persistent_state != after.persistent_state {
        let encoded = serde_json::to_vec(&after.persistent_state)
            .context("encode the generation's durable state")?;
        if encoded.len() > MAX_PERSISTENT_STATE_BYTES {
            bail!(
                "durable generation state is {} bytes, above the {MAX_PERSISTENT_STATE_BYTES}-byte limit",
                encoded.len()
            );
        }
    }
    let mut before_ids = before
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<Vec<_>>();
    let mut after_ids = after
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<Vec<_>>();
    before_ids.sort_unstable();
    after_ids.sort_unstable();
    if before_ids != after_ids || before_ids.windows(2).any(|ids| ids[0] == ids[1]) {
        bail!(
            "desktop migration must preserve every canonical window exactly once, but returned \
             {after_ids:?} against the {before_ids:?} it was given"
        );
    }
    if let Some(id) = after.focused_window.filter(|id| !after_ids.contains(id)) {
        bail!("desktop migration focused window {id}, which is not one of {after_ids:?}");
    }
    // Zero is the protocol's word for an uncorrelated launch, which every
    // window nobody launched carries. A hold naming it would be delivered to
    // whichever of those took the keyboard next.
    if after
        .keyboard_hold
        .is_some_and(|hold| hold.launch_context == 0)
    {
        bail!("a keyboard hold must name the nonzero context of one launch");
    }
    // Typing kept while the session is protected would be typing kept from the
    // passphrase field, and delivered to a program once the curtain lifts.
    if before.power.lock_required && after.keyboard_hold.is_some() {
        bail!("session protection allows no keyboard hold");
    }
    validate_claimed_pointer_buttons(&after.claimed_pointer_buttons)?;
    validate_claimed_swipe_fingers(&after.claimed_swipe_fingers)?;
    if let Some(hold) = after.pointer_hold {
        // A held pointer is a gesture over a program's window, and a lock
        // curtain has no program under it to make one over.
        if before.power.lock_required {
            bail!("session protection allows no pointer hold");
        }
        // Holding the pointer for a window that is gone, or one nobody can
        // see, would leave a gesture running over nothing.
        if !after
            .windows
            .iter()
            .any(|window| window.id == hold.window && window.mapped && window.presentation.shown)
        {
            bail!(
                "the desktop held the pointer for window {}, which is not a shown window",
                hold.window
            );
        }
    }
    // A window the desktop is not showing receives no pointer input either, so
    // letting it keep the keyboard would type into something nobody can see.
    if let Some(id) = after.focused_window.filter(|id| {
        after
            .windows
            .iter()
            .any(|window| window.id == *id && !window.presentation.shown)
    }) {
        bail!(
            "desktop migration focused window {id} while withholding it from the desktop; a \
             window nobody can see must not hold the keyboard"
        );
    }
    for prior in &before.windows {
        let current = after
            .windows
            .iter()
            .find(|window| window.id == prior.id)
            .expect("window identifiers were compared above");
        if current.presentation.retain_focus {
            anyhow::ensure!(
                current.mapped
                    && current.presentation.shown
                    && current.client_connection != 0
                    && after.appearance.scene_plane != ScenePlane::Exclusive,
                "retained focus requires a shown, connected window on an interactive desktop"
            );
            anyhow::ensure!(
                prior.presentation.retain_focus || before.focused_window == Some(prior.id),
                "only the outgoing focused window may begin retaining focus"
            );
            anyhow::ensure!(
                !after
                    .windows
                    .iter()
                    .any(|window| Some(window.id) == after.focused_window
                        && window.id != current.id
                        && window.client_connection == current.client_connection),
                "retained focus must end when input returns to its connection"
            );
        }
        if prior.mapped != current.mapped {
            bail!(
                "desktop migration changed the window's broker-owned mapping fact for window {}",
                prior.id
            );
        }
        if prior.application_id != current.application_id {
            bail!(
                "desktop migration changed the broker-owned application identity of window {} \
                 from {:?} to {:?}",
                prior.id,
                prior.application_id,
                current.application_id
            );
        }
        if prior.application_instance != current.application_instance {
            bail!(
                "desktop migration changed the broker-owned application instance of window {}",
                prior.id
            );
        }
        if prior.external_parent_handles != current.external_parent_handles {
            bail!(
                "desktop migration changed the broker-owned external parent handles of window {}",
                prior.id
            );
        }
        if current.external_parent_handles.len() > MAX_WINDOW_PARENT_HANDLES
            || current.external_parent_handles.iter().any(|handle| {
                handle.is_empty()
                    || handle.len() > MAX_WINDOW_PARENT_HANDLE_BYTES
                    || handle.chars().any(char::is_control)
                    || !(handle.starts_with("wayland:") || handle.starts_with("x11:"))
            })
        {
            bail!("window {} has invalid external parent handles", prior.id);
        }
        if prior.launch_context != current.launch_context {
            bail!(
                "desktop migration changed the broker-owned launch context of window {} from {} to {}",
                prior.id,
                prior.launch_context,
                current.launch_context
            );
        }
        if prior.client_connection != current.client_connection {
            bail!(
                "desktop migration changed the broker-owned client connection of window {} from {} \
                 to {}",
                prior.id,
                prior.client_connection,
                current.client_connection
            );
        }
        // Client/broker negotiate `decoration` before the generation sees the window; mutating it
        // would let a generation hide a client's title bar and draw a second one, so it uses
        // `presentation.frame` instead.
        if prior.decoration != current.decoration {
            bail!(
                "desktop migration changed the client-negotiated decoration of window {} from \
                 {:?} to {:?}",
                prior.id,
                prior.decoration,
                current.decoration
            );
        }
        // `client_modal` is a client-declared parent relation; letting a generation rewrite it
        // would allow forging parent-child links to place, stack, or close unrelated windows.
        if prior.client_modal != current.client_modal {
            bail!(
                "desktop migration changed the client-declared modal hint of window {}",
                prior.id
            );
        }
        if prior.parent != current.parent {
            bail!(
                "desktop migration changed the client-declared parent of window {} from {:?} to \
                 {:?}",
                prior.id,
                prior.parent,
                current.parent
            );
        }
        // `arrival` records a past placement moment; letting a generation rewrite it would allow
        // falsely claiming placement or re-placing a window already positioned where the user
        // asked.
        if prior.arrival != current.arrival {
            bail!(
                "desktop migration changed how window {} arrived, from {:?} to {:?}",
                prior.id,
                prior.arrival,
                current.arrival
            );
        }
        // `client_size` is the client's own size request; rewriting it would let a generation wrap
        // a title bar and focus ring around a size the client never drew at, so desktop sizing
        // belongs in `rectangle`.
        if prior.client_size != current.client_size {
            bail!(
                "desktop migration changed the size window {}'s own client asked for, from {:?} \
                 to {:?}",
                prior.id,
                prior.client_size,
                current.client_size
            );
        }
        // `size_limits` is client-declared; letting a generation rewrite it could falsely present
        // any window as having a fixed picture it never declared.
        if prior.size_limits != current.size_limits || !current.size_limits.is_bounded() {
            bail!(
                "desktop migration changed or unbounded the size limits window {}'s own client \
                 stated, from {:?} to {:?}",
                prior.id,
                prior.size_limits,
                current.size_limits
            );
        }
        // `content_fit` is generation-declared, so only bounds are checked (positive extents,
        // surface-quadrant source, no broker arithmetic overflow); non-empty client area is
        // enforced by the frame check below.
        if let Some(fit) = current
            .presentation
            .content_fit
            .filter(|fit| !fit.is_bounded())
        {
            bail!(
                "desktop migration declared an invalid content fit for window {}: client {:?} and \
                 source {:?}; every extent must lie in 1..={MAX_WINDOW_CONTENT_EXTENT} and the \
                 source must start at or after the surface's own corner",
                prior.id,
                fit.client,
                fit.source
            );
        }
        // `menu_entries` are client-declared; letting a generation edit them could spoof labels and
        // tags under the client's name, so generations activate entries via actions instead.
        if prior.menu_entries != current.menu_entries {
            bail!(
                "desktop migration rewrote the client-declared menu entries of window {}; a \
                 generation chooses what its menus show, not what a client offered",
                prior.id
            );
        }
        // Omit title values from the error because it reaches the journal and window titles are
        // user content.
        if prior.title != current.title {
            bail!(
                "desktop migration changed the client-owned title of window {}",
                prior.id
            );
        }
        if current.title.len() > MAX_WINDOW_TITLE_BYTES {
            bail!(
                "desktop migration carried a {}-byte title for window {}, above the \
                 {MAX_WINDOW_TITLE_BYTES}-byte limit",
                current.title.len(),
                prior.id
            );
        }
        // Omit client_app_id values from the error because it reaches the journal and client
        // identity is user content.
        if prior.client_app_id != current.client_app_id {
            bail!(
                "desktop migration changed the client-declared application identity of window {}",
                prior.id
            );
        }
        if current.client_app_id.len() > MAX_CLIENT_APP_ID_BYTES {
            bail!(
                "desktop migration carried a {}-byte client application identity for window {}, \
                 above the {MAX_CLIENT_APP_ID_BYTES}-byte limit",
                current.client_app_id.len(),
                prior.id
            );
        }
    }
    validate_inlay_migration(before, after)?;
    validate_layer_surface_migration(before, after)?;
    if before.open_path_links != after.open_path_links {
        bail!("a desktop generation may not edit the launches waiting for an answer about a link");
    }
    validate_open_path_links(&after.open_path_links)?;
    // `pointer_cursor` is the client's own cursor request (rewriting it could hold a released
    // cursor or spoof an unrequested one); the desktop separately controls the actual rendered
    // drawing.
    if before.pointer_cursor != after.pointer_cursor {
        bail!(
            "desktop migration changed the cursor the client under the pointer asked for, from \
             {:?} to {:?}",
            before.pointer_cursor,
            after.pointer_cursor
        );
    }
    if !after.pointer.x.is_finite() || !after.pointer.y.is_finite() {
        bail!(
            "desktop migration produced a non-finite pointer at ({}, {})",
            after.pointer.x,
            after.pointer.y
        );
    }
    if !after.outputs.is_empty()
        && !after
            .outputs
            .iter()
            .any(|output| output.contains(after.pointer))
    {
        bail!(
            "desktop migration produced a pointer at ({}, {}), which is on none of {:?}",
            after.pointer.x,
            after.pointer.y,
            after.outputs
        );
    }
    // Rejects out-of-range `wake_after_micros` rather than clamping: each wake costs a round-trip
    // and frame, and running at another rate would mask broken desktop timekeeping.
    if let Some(micros) = after
        .wake_after_micros
        .filter(|micros| !(MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(micros))
    {
        bail!(
            "desktop migration asked to be woken after {micros} microseconds, outside the \
             {MIN_DESKTOP_WAKE_MICROS}..={MAX_DESKTOP_WAKE_MICROS} the broker honours"
        );
    }
    validate_window_art(before, after)?;
    let cursor_extent = MAX_CURSOR_EXTENT * SCENE_UNITS_PER_PIXEL;
    if after.appearance.background_rgba[3] != 255 {
        bail!(
            "desktop migration produced a background that is not opaque: rgba {:?}",
            after.appearance.background_rgba
        );
    }
    if after
        .appearance
        .held_desktop_frame
        .is_some_and(|frame| frame.frame == 0)
    {
        bail!("desktop migration named held desktop frame zero");
    }
    if after.appearance.scene_plane == ScenePlane::Exclusive
        && after.appearance.held_desktop_frame.is_some()
    {
        bail!("an exclusive desktop scene cannot retain pixels from the desktop beneath it");
    }
    if matches!(
        (
            before.appearance.held_desktop_frame,
            after.appearance.held_desktop_frame,
        ),
        (Some(before), Some(after)) if before.frame != after.frame
    ) {
        bail!("desktop migration replaced a held desktop frame without releasing the previous one");
    }
    validate_x_settings(&after.appearance.x_settings)?;
    validate_x_resources(&after.appearance.x_resources)?;
    validate_output_colors(&after.appearance.output_colors, &after.displays)?;
    if let Some(companion) = &after.appearance.cursor_companion {
        companion
            .validate()
            .context("desktop migration produced an invalid pointer companion")?;
    }
    if let Some(swing) = &after.appearance.cursor_swing {
        swing
            .validate(after.appearance.cursor.len())
            .context("desktop migration produced an invalid swinging cursor")?;
    }
    if let Some(sleep) = &after.appearance.cursor_sleep {
        sleep
            .validate()
            .context("desktop migration produced an invalid sleeping cursor")?;
    }
    if let Some(dizzy) = &after.appearance.cursor_dizzy {
        dizzy
            .validate()
            .context("desktop migration produced an invalid dizzy spell")?;
    }
    if let Some(comet) = &after.appearance.cursor_comet {
        comet
            .validate()
            .context("desktop migration produced an invalid comet's tail")?;
    }
    if after.appearance.cursor.is_empty() || after.appearance.cursor.len() > MAX_CURSOR_SPANS {
        bail!(
            "desktop migration produced {} cursor spans, outside the 1..={MAX_CURSOR_SPANS} a \
             drawable cursor takes",
            after.appearance.cursor.len()
        );
    }
    if let Some((index, span)) = after
        .appearance
        .cursor
        .iter()
        .enumerate()
        .find(|(_, span)| {
            span.rgba[3] == 0
                || !is_premultiplied(span.rgba)
                || !(1..=cursor_extent).contains(&span.width)
                || !(1..=cursor_extent).contains(&span.height)
                || !(-cursor_extent..=cursor_extent).contains(&span.dx)
                || !(-cursor_extent..=cursor_extent).contains(&span.dy)
        })
    {
        bail!(
            "desktop migration produced an invalid cursor span at index {index} of {}: \
             {}x{} at ({}, {}), rgba {:?}; a span is invisible at alpha 0, no color channel \
             may be greater than alpha, and every extent must lie within {cursor_extent} scene \
             units of the hotspot",
            after.appearance.cursor.len(),
            span.width,
            span.height,
            span.dx,
            span.dy,
            span.rgba
        );
    }
    for composition in [
        Composition {
            name: "declarative scene",
            elements: &after.scene,
            rasters: &after.scene_rasters,
            identity: after.scene_id,
            held: &before.scene,
            held_rasters: &before.scene_rasters,
            held_identity: before.scene_id,
            layer: CompositionLayer::Foreground,
        },
        Composition {
            name: "desktop background",
            elements: &after.background,
            rasters: &after.background_rasters,
            identity: after.background_id,
            held: &before.background,
            held_rasters: &before.background_rasters,
            held_identity: before.background_id,
            layer: CompositionLayer::Background,
        },
        Composition {
            name: "application-capture scene",
            elements: &after.capture_scene,
            rasters: &after.capture_scene_rasters,
            identity: after.capture_scene_id,
            held: &before.capture_scene,
            held_rasters: &before.capture_scene_rasters,
            held_identity: before.capture_scene_id,
            // The list normally mirrors the visible scene, including its
            // pointer-opaque metadata. Capture never hit-tests it, but keeping
            // the metadata permits an exact scene copy without a lossy rewrite.
            layer: CompositionLayer::Foreground,
        },
    ] {
        validate_composition(&composition, &after.outputs, &after.displays)?;
    }
    // Both visible+background and capture+background combinations must fit on each display, and all
    // three share one initial/restore message; lists omitted as shorthand are measured using their
    // held lists.
    let elements = busiest_display_primitives(
        scene,
        scene_rasters,
        background,
        background_rasters,
        &after.outputs,
    );
    if elements > MAX_SCENE_ELEMENTS {
        bail!(
            "desktop migration put {elements} scene elements on one display, across its scene \
             and its desktop background, above the {MAX_SCENE_ELEMENTS} the broker draws \
             there; the generation's own detail ladder is what has to shed them"
        );
    }
    let carried = scene
        .len()
        .saturating_add(scene_rasters.len())
        .saturating_add(capture_scene.len())
        .saturating_add(capture_scene_rasters.len())
        .saturating_add(background.len())
        .saturating_add(background_rasters.len());
    if carried > MAX_DESKTOP_SCENE_ELEMENTS {
        bail!(
            "desktop migration carried {carried} scene elements across its visible scene, \
             application-capture scene, and desktop background, above the \
             {MAX_DESKTOP_SCENE_ELEMENTS} one response may hold however many displays they are \
             spread over; the generation's own detail ladder is what has to shed them"
        );
    }
    let capture_elements = busiest_display_primitives(
        capture_scene,
        capture_scene_rasters,
        background,
        background_rasters,
        &after.outputs,
    );
    if capture_elements > MAX_SCENE_ELEMENTS {
        bail!(
            "desktop migration produced an application-capture composition above the renderer's scene bounds"
        );
    }
    let raster_bytes = scene_rasters
        .iter()
        .chain(capture_scene_rasters)
        .chain(background_rasters)
        .try_fold(0_usize, |total, element| {
            total.checked_add(element.image.pixels.len())
        })
        .unwrap_or(usize::MAX);
    if raster_bytes > MAX_DESKTOP_RASTER_BYTES {
        bail!(
            "desktop migration carried {raster_bytes} decoded raster bytes across its visible \
             scene, application-capture scene, and desktop background, above the \
             {MAX_DESKTOP_RASTER_BYTES} one desktop state may hold"
        );
    }
    if let Some(window) = after.windows.iter().find(|window| {
        let rectangle = window.rectangle;
        rectangle.width <= 0
            || rectangle.height <= 0
            || rectangle.x.checked_add(rectangle.width).is_none()
            || rectangle.y.checked_add(rectangle.height).is_none()
    }) {
        bail!(
            "desktop migration produced an invalid rectangle for window {}: {:?}; a window \
             must be positive and its edges must fit the broker's geometry",
            window.id,
            window.rectangle
        );
    }
    // Frame insets are bounded by chrome limits and checked against the window's current size so a
    // shrinking window cannot leave less client area than a client can draw into.
    if let Some(window) = after
        .windows
        .iter()
        .filter(|window| !window.presentation.frame.is_none())
        .find(|window| {
            let frame = window.presentation.frame;
            frame
                .sides()
                .iter()
                .any(|side| !(0..=MAX_WINDOW_FRAME).contains(side))
                || window.rectangle.width - frame.left - frame.right <= 0
                || window.rectangle.height - frame.top - frame.bottom <= 0
        })
    {
        let frame = window.presentation.frame;
        bail!(
            "desktop migration kept {}px top, {}px right, {}px bottom and {}px left of window \
             {}'s {}x{} rectangle for its own frame, leaving {}x{} for the client; every side \
             must lie in 0..={MAX_WINDOW_FRAME} and what is left must still be a window",
            frame.top,
            frame.right,
            frame.bottom,
            frame.left,
            window.id,
            window.rectangle.width,
            window.rectangle.height,
            i64::from(window.rectangle.width) - i64::from(frame.left) - i64::from(frame.right),
            i64::from(window.rectangle.height) - i64::from(frame.top) - i64::from(frame.bottom)
        );
    }
    if !after.outputs.is_empty() {
        if let Some(window) = after.windows.iter().find(|window| {
            window.rectangle.width <= 0
                || window.rectangle.height <= 0
                || !after
                    .outputs
                    .iter()
                    .any(|output| rectangle_reaches(window.rectangle, *output))
        }) {
            bail!(
                "desktop migration produced an invalid or unreachable rectangle for window {}: \
                 {}x{} at ({}, {}), spanning x {}..{} and y {}..{}; a window must be positive \
                 and stand at least partly on one of {:?}",
                window.id,
                window.rectangle.width,
                window.rectangle.height,
                window.rectangle.x,
                window.rectangle.y,
                window.rectangle.x,
                i64::from(window.rectangle.x) + i64::from(window.rectangle.width),
                window.rectangle.y,
                i64::from(window.rectangle.y) + i64::from(window.rectangle.height),
                after.outputs
            );
        }
    }
    Ok(())
}

fn validate_window_art(before: &DesktopState, after: &DesktopState) -> Result<()> {
    let appearance = &after.appearance;
    if appearance.foreground.len() > MAX_CURSOR_SPANS || appearance.window_overlays.len() > 16 {
        bail!("generation window art exceeds its bounded resource count");
    }
    if appearance.foreground.iter().any(|item| {
        item.pointer_opaque
            || item.rgba[3] == 0
            || !is_premultiplied(item.rgba)
            || item.rectangle.width <= 0
            || item.rectangle.height <= 0
            || !after
                .outputs
                .iter()
                .any(|output| item.rectangle.fits(*output))
    }) {
        bail!(
            "generation foreground art must be visible, premultiplied, noninteractive and inside \
             an output"
        );
    }
    let decorative = &appearance.decorative_overlay;
    if appearance.scene_plane == ScenePlane::Exclusive && !decorative.is_empty() {
        bail!("generation decorative overlay art is forbidden on exclusive planes");
    }
    if decorative.elements.len() > MAX_DECORATIVE_OVERLAY_SOLIDS
        || decorative.boxes.len() > MAX_DECORATIVE_OVERLAY_BOXES
    {
        bail!("generation decorative overlay art exceeds its bounded resource count");
    }
    if decorative.elements.iter().any(|item| {
        item.pointer_opaque
            || item.rgba[3] == 0
            || !is_premultiplied(item.rgba)
            || item.rectangle.width <= 0
            || item.rectangle.height <= 0
            || !after
                .outputs
                .iter()
                .any(|output| item.rectangle.fits(*output))
    }) {
        bail!(
            "generation decorative overlay art must be visible, premultiplied, noninteractive and \
             inside an output"
        );
    }
    for placement in &decorative.boxes {
        placement
            .value
            .shape
            .validate_placed(&placement.clip, &after.outputs)?;
        placement.value.validate_paint()?;
    }
    validate_scene_boxes(&decorative.boxes, decorative.elements.len())
        .context("generation decorative overlay box has an invalid insertion point")?;
    let unmagnified = &appearance.unmagnified;
    if unmagnified.elements.len() > MAX_UNMAGNIFIED_SOLIDS {
        bail!(
            "generation unmagnified art carries {} solid elements, above the \
             {MAX_UNMAGNIFIED_SOLIDS} allowed",
            unmagnified.elements.len()
        );
    }
    if unmagnified.elements.iter().any(|item| {
        item.pointer_opaque
            || item.rgba[3] == 0
            || !is_premultiplied(item.rgba)
            || item.rectangle.width <= 0
            || item.rectangle.height <= 0
            || !after
                .outputs
                .iter()
                .any(|output| item.rectangle.fits(*output))
    }) {
        bail!(
            "generation unmagnified art must be visible, premultiplied, noninteractive and inside \
             an output"
        );
    }
    validate_raster_elements(
        "unmagnified art",
        CompositionLayer::Foreground,
        unmagnified.elements.len(),
        &unmagnified.rasters,
        &after.outputs,
        &after.displays,
    )?;
    if unmagnified.rasters.iter().any(|item| item.pointer_opaque) {
        bail!("generation unmagnified art rasters must be noninteractive");
    }
    let unmagnified_raster_bytes = unmagnified
        .rasters
        .iter()
        .try_fold(0_usize, |total, element| {
            total.checked_add(element.image.pixels.len())
        })
        .unwrap_or(usize::MAX);
    if unmagnified_raster_bytes > MAX_RASTER_IMAGE_BYTES {
        bail!(
            "generation unmagnified art carried {unmagnified_raster_bytes} decoded raster bytes, \
             above the {MAX_RASTER_IMAGE_BYTES} allowed"
        );
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut elements = 0_usize;
    for overlay in &appearance.window_overlays {
        elements = elements.saturating_add(overlay.scene.len());
        if overlay.id == 0
            || !ids.insert(overlay.id)
            || elements > MAX_SCENE_ELEMENTS
            || overlay.rectangle.width <= 0
            || overlay.rectangle.height <= 0
            || overlay.rectangle.width > 8192
            || overlay.rectangle.height > 8192
            || !after
                .windows
                .iter()
                .any(|window| window.id == overlay.parent)
            || before
                .appearance
                .window_overlays
                .iter()
                .any(|old| old.id == overlay.id && old.parent != overlay.parent)
            || overlay.scene.iter().any(|item| {
                item.rgba[3] == 0
                    || !is_premultiplied(item.rgba)
                    || !item.rectangle.fits(overlay.rectangle)
            })
        {
            bail!("generation window overlay has invalid bounds, art, identity or parent");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;

    #[test]
    fn migration_holds_claimed_buttons_protection_drag_and_scroll_bounds() {
        let before = state();
        let mut after = before.clone();
        after.keyboard_hold = Some(KeyboardHold {
            launch_context: 257,
        });
        after.claimed_pointer_buttons = vec![0x112, 0x113];
        after.pointer_hold = Some(PointerHold { window: 9 });
        validate_migration(&before, &after).unwrap();

        let mut zero_hold = before.clone();
        zero_hold.keyboard_hold = Some(KeyboardHold { launch_context: 0 });
        assert!(validate_migration(&before, &zero_hold).is_err());

        for claimed in [
            vec![0x110],
            vec![0x112, 0x112],
            vec![0x10f],
            vec![0x118],
            vec![0x111; MAX_CLAIMED_POINTER_BUTTONS + 1],
        ] {
            let mut bad = after.clone();
            bad.claimed_pointer_buttons = claimed;
            assert!(validate_migration(&before, &bad).is_err());
        }
        let mut bad_hold = after.clone();
        bad_hold.pointer_hold = Some(PointerHold { window: 10 });
        assert!(validate_migration(&before, &bad_hold).is_err());
        let mut hidden_hold = after;
        hidden_hold.windows[0].presentation.shown = false;
        hidden_hold.focused_window = None;
        assert!(validate_migration(&before, &hidden_hold).is_err());

        let mut protected = state();
        protected.power.lock_required = true;
        assert!(validate_migration(&protected, &protected).is_err());
        let mut locked = protected.clone();
        locked.focused_window = None;
        locked.appearance.scene_plane = ScenePlane::Exclusive;
        locked.claimed_pointer_buttons = vec![0x112];
        validate_migration(&protected, &locked).unwrap();
        for mutate in [
            (|s: &mut DesktopState| s.power.lock_required = false) as fn(&mut DesktopState),
            |s| {
                s.keyboard_hold = Some(KeyboardHold {
                    launch_context: 257,
                })
            },
            |s| s.pointer_hold = Some(PointerHold { window: 9 }),
        ] {
            let mut bad = locked.clone();
            mutate(&mut bad);
            assert!(validate_migration(&protected, &bad).is_err());
        }

        let mut dragged = before.clone();
        dragged.active_drag = Some(ActiveDrag {
            id: DesktopDragId(1),
            native_files: true,
        });
        assert!(validate_migration(&before, &dragged).is_err());
        let mut drag_before = before.clone();
        drag_before.active_drag = dragged.active_drag;
        validate_migration(&drag_before, &dragged).unwrap();
        dragged.active_drag = None;
        assert!(validate_migration(&drag_before, &dragged).is_err());
        dragged.active_drag = Some(ActiveDrag {
            id: DesktopDragId(2),
            native_files: true,
        });
        assert!(validate_migration(&drag_before, &dragged).is_err());

        assert!(
            valid_scroll_step(0.0, 12.5) && valid_scroll_step(-MAX_SCROLL_STEP, MAX_SCROLL_STEP)
        );
        for (dx, dy) in [
            (0.0, 0.0),
            (MAX_SCROLL_STEP + 1.0, 0.0),
            (f64::NAN, 1.0),
            (1.0, f64::INFINITY),
        ] {
            assert!(!valid_scroll_step(dx, dy));
        }
    }

    #[test]
    fn migration_premultiplied_solids_and_rejection_diagnostics() {
        let before = state();
        fn solid(rgba: [u8; 4]) -> SolidSceneElement {
            SolidSceneElement {
                rectangle: SceneRect {
                    x: 0,
                    y: 0,
                    width: SCENE_UNITS_PER_PIXEL,
                    height: SCENE_UNITS_PER_PIXEL,
                },
                rgba,
                pointer_opaque: false,
            }
        }
        let mut adorned = before.clone();
        adorned.scene = vec![solid([128; 4]), solid([128; 4])];
        adorned.scene_id = composition_identity(&adorned.scene, &[]);
        adorned.appearance.gpu_scene.scene_decorations = vec![[0, 1]];
        validate_migration(&before, &adorned).unwrap();
        let mut retained = adorned.clone();
        retained.scene.clear();
        validate_migration(&adorned, &retained).unwrap();
        for invalid in [
            vec![[0, 0]],
            vec![[1, 3]],
            vec![[0, 2], [1, 2]],
            vec![[1, 2], [0, 1]],
            vec![[0, 1]; 17],
        ] {
            retained.appearance.gpu_scene.scene_decorations = invalid;
            assert!(validate_migration(&adorned, &retained).is_err());
        }
        adorned.scene[0].pointer_opaque = true;
        adorned.scene_id = composition_identity(&adorned.scene, &[]);
        assert!(validate_migration(&before, &adorned)
            .unwrap_err()
            .to_string()
            .contains("interactive shell decoration"));

        struct SceneCase(&'static str, fn(&DesktopState, [u8; 4]) -> DesktopState);
        let lists = [
            SceneCase("cursor", |b, rgba| {
                let mut a = b.clone();
                a.appearance.cursor[0].rgba = rgba;
                a
            }),
            SceneCase("foreground", |b, rgba| {
                let mut a = b.clone();
                a.appearance.foreground = vec![solid(rgba)];
                a
            }),
            SceneCase("decorative overlay", |b, rgba| {
                let mut a = b.clone();
                a.appearance.decorative_overlay.elements = vec![solid(rgba)];
                a
            }),
            SceneCase("unmagnified", |b, rgba| {
                let mut a = b.clone();
                a.appearance.unmagnified.elements = vec![solid(rgba)];
                a
            }),
            SceneCase("window overlay", |b, rgba| {
                let mut a = b.clone();
                a.appearance.window_overlays = vec![WindowOverlay {
                    id: 1,
                    parent: a.windows[0].id,
                    rectangle: Rect {
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1,
                    },
                    keyboard: false,
                    scene: vec![solid(rgba)],
                }];
                a
            }),
        ];
        for SceneCase(name, build) in lists {
            validate_migration(&before, &build(&before, [128; 4])).unwrap();
            for over in [[129, 0, 0, 128], [0, 129, 0, 128], [0, 0, 2, 1]] {
                let err = format!(
                    "{:#}",
                    validate_migration(&before, &build(&before, over)).unwrap_err()
                );
                assert!(err.contains(name), "{name}: {err}");
            }
        }

        struct StateMutation(fn(&mut DesktopState), &'static str);
        let cases = [
            StateMutation(
                |s| {
                    s.windows[0].rectangle = Rect {
                        x: 1_920,
                        y: 20,
                        width: 900,
                        height: 600,
                    }
                },
                "window 9",
            ),
            StateMutation(
                |s| {
                    s.pointer = Point {
                        x: 4_000.0,
                        y: 20.0,
                    }
                },
                "(4000, 20)",
            ),
            StateMutation(|s| s.focused_window = Some(4_242), "4242"),
            StateMutation(|s| s.windows[0].presentation.shown = false, "window 9"),
            StateMutation(|s| s.windows[0].mapped = false, "window 9"),
            StateMutation(
                |s| s.windows[0].application_id = Some("something-else".to_owned()),
                "something-else",
            ),
            StateMutation(|s| s.windows.clear(), "[9]"),
        ];
        for StateMutation(mutate, expected) in cases {
            let mut after = before.clone();
            mutate(&mut after);
            let err = format!("{:#}", validate_migration(&before, &after).unwrap_err());
            assert!(err.contains(expected), "{expected} missing in {err}");
        }
    }
}
