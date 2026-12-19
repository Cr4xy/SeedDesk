// Suite invariant: the forecast card is strictly decorative and must never interfere with
// passphrase input, field state, or unlocking.

/// One forecast to draw, standing in for a published forecast card. Twelve hours and seven days, so a strip of five has somewhere to
/// walk and an end to stop at.
fn sample_forecast() -> LockForecastReport {
    let hours = (0..12)
        .map(|index: i64| LockForecastMoment {
            caption: format!("{:02}", (14 + index) % 24),
            when: format!("Today {:02}:00", (14 + index) % 24),
            sky: if index % 3 == 0 {
                LockSky::Clear
            } else {
                LockSky::Rain
            },
            daylight: index < 5,
            temperature: Some(18.0 - index as f64 / 2.0),
            probability: Some(f64::from(u32::try_from(index).unwrap_or(0) * 5)),
            precipitation: Some(index as f64 / 10.0),
        })
        .collect();
    let days = (0..7)
        .map(|index: i64| LockForecastMoment {
            caption: format!("D{index}"),
            when: format!("Day {index}"),
            sky: LockSky::PartlyCloudy,
            daylight: true,
            temperature: Some(20.0 + index as f64),
            probability: Some(10.0),
            precipitation: Some(1.5),
        })
        .collect();
    LockForecastReport {
        title: "Sky over the city".to_owned(),
        place: "Berlin".to_owned(),
        age: "12 minutes ago".to_owned(),
        now: LockForecastMoment {
            caption: "Now".to_owned(),
            when: "Now".to_owned(),
            sky: LockSky::Clear,
            daylight: true,
            temperature: Some(18.4),
            probability: None,
            precipitation: Some(0.0),
        },
        now_detail: "feels 17\u{b0} \u{b7} 12 km/h NW".to_owned(),
        hours,
        days,
    }
}

fn locked_with_weather() -> DesktopState {
    hold_lock_forecast(Some(sample_forecast()));
    let mut state = locked_state();
    state.outputs = vec![Rect {
        width: 1_280,
        height: 800,
        ..output()
    }];
    rehome_displays(&mut state);
    let state = migrate_state(state);
    assert!(
        lock_forecast_card(&state).is_some(),
        "the fixture's screen must have the room to draw a card"
    );
    state
}

fn forecast_view(state: &DesktopState) -> LockForecastView {
    lock_of(state).forecast
}

fn weather_layout(state: &DesktopState) -> LockForecastLayout {
    lock_forecast_layout(lock_forecast_card(state).expect("the card must be standing"))
}

fn press_weather(state: DesktopState, control: LockForecastControl) -> DesktopState {
    let box_rectangle = lock_forecast_control_box(&weather_layout(&state), control);
    let at = center_of(box_rectangle);
    let (state, action) = press_at(state, at.x, at.y);
    assert_eq!(
        action,
        DesktopAction::None,
        "no press on a locked screen may ask the broker for anything"
    );
    state
}

#[test]
fn a_screen_with_no_forecast_is_exactly_the_screen_the_lock_always_drew() {
    release_lock_forecast();
    let state = locked_state();
    let layout = lock_layout(output()).expect("the prompt must fit");
    assert_eq!(layout.forecast, None);
    assert_eq!(
        layout.clock,
        output().y + (output().height - lock_prompt_height()) / 2,
        "with no card, the prompt stands exactly where it always did"
    );
    assert!(lock_forecast_card(&state).is_none());
    assert!(
        !state
            .scene
            .iter()
            .any(|element| element.rgba == lock_forecast_control_rgba()),
        "a screen with no forecast draws none of the card's controls"
    );
}

#[test]
fn the_card_stands_under_the_prompt_and_a_short_screen_keeps_the_prompt_alone() {
    let state = locked_with_weather();
    let output = state.outputs[0];
    let layout = lock_layout(output).expect("the prompt must fit");
    let card = layout.forecast.expect("this screen has room for the card");
    assert_eq!(
        layout.clock,
        output.y + (output.height - lock_prompt_and_forecast_height()) / 2,
        "prompt and card are centered as one column"
    );
    // Places the card below PAM's reserved message block (not just the answer line) so mid-attempt
    // hardware prompts from PAM cannot overlap the forecast.
    assert_eq!(card.y, layout.messages.bottom() + lock_forecast_gap());
    assert!(layout.messages.y > layout.answer);
    assert_eq!(card.width, lock_forecast_width());
    assert_eq!(card.height, lock_forecast_height());
    assert!(
        card.bottom() + lock_forecast_margin() <= output.bottom(),
        "the card must stand clear of the bottom edge"
    );
    assert!(
        layout.field.y > layout.date,
        "the field is still under the clock"
    );

    // A display too short for both keeps the prompt, and keeps it exactly
    // where a display that never had a card puts it. Losing the field to make
    // room for the weather would be losing the way back into the session.
    let short = Rect {
        height: lock_prompt_height() + 40,
        ..output
    };
    let cramped = lock_layout(short).expect("the prompt still fits");
    assert_eq!(cramped.forecast, None);
    assert_eq!(
        cramped.clock,
        short.y + (short.height - lock_prompt_height()) / 2
    );
    let _ = state;
}

#[test]
fn every_control_the_card_draws_is_one_a_press_finds_where_it_is_drawn() {
    let state = locked_with_weather();
    let card = lock_forecast_card(&state).expect("the card must be standing");
    let layout = lock_forecast_layout(card);
    let controls = lock_forecast_controls(&layout);
    assert_eq!(
        controls.len(),
        4 + LockForecastReading::ALL.len() + LOCK_FORECAST_CELLS,
        "the card offers both spans, all three readings, both pages, and every cell"
    );
    for (index, (control, box_rectangle)) in controls.iter().enumerate() {
        assert!(
            box_rectangle.x >= card.x
                && box_rectangle.y >= card.y
                && box_rectangle.right() <= card.right()
                && box_rectangle.bottom() <= card.bottom(),
            "{control:?} is drawn outside the card it belongs to"
        );
        for (other, other_box) in controls.iter().skip(index + 1) {
            assert!(
                box_rectangle.x >= other_box.right()
                    || other_box.x >= box_rectangle.right()
                    || box_rectangle.y >= other_box.bottom()
                    || other_box.y >= box_rectangle.bottom(),
                "{control:?} and {other:?} overlap, so one of them can never be pressed"
            );
        }
        let mut at = state.clone();
        at.pointer = center_of(*box_rectangle);
        assert_eq!(
            lock_forecast_control_at(&at),
            Some(*control),
            "the middle of {control:?} must find {control:?}"
        );
    }
    let mut beside = state.clone();
    beside.pointer = pt(f64::from(card.x) - 4.0, f64::from(card.y) + 4.0);
    assert_eq!(lock_forecast_control_at(&beside), None);
}

#[test]
fn the_cards_controls_change_what_it_shows_and_nothing_else() {
    let state = locked_with_weather();
    let state = type_passphrase(state, "seed");
    assert_eq!(lock_of(&state).typed, 4);
    assert_eq!(forecast_view(&state), LockForecastView::default());

    let state = press_weather(state, LockForecastControl::Days);
    assert!(forecast_view(&state).days);
    let state = press_weather(state, LockForecastControl::Hours);
    assert!(!forecast_view(&state).days);

    let state = press_weather(
        state,
        LockForecastControl::Reading(LockForecastReading::Chance),
    );
    assert_eq!(forecast_view(&state).reading, LockForecastReading::Chance);

    let state = press_weather(state, LockForecastControl::Later);
    assert_eq!(forecast_view(&state).first, 5);
    let state = press_weather(state, LockForecastControl::Earlier);
    assert_eq!(forecast_view(&state).first, 0);

    let state = press_weather(state, LockForecastControl::Cell(2));
    assert_eq!(forecast_view(&state).selected, Some(2));
    let state = press_weather(state, LockForecastControl::Cell(2));
    assert_eq!(forecast_view(&state).selected, None);

    assert_eq!(lock_of(&state).typed, 4);
    assert_eq!(lock_secret_length(), 4);
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn the_card_takes_only_keys_the_passphrase_field_never_had_a_use_for() {
    let state = locked_with_weather();
    let mut state = state;
    for (evdev_code, expected) in [
        (RIGHT_EVDEV_CODE, Some(0)),
        (RIGHT_EVDEV_CODE, Some(1)),
        (LEFT_EVDEV_CODE, Some(0)),
        (LEFT_EVDEV_CODE, None),
    ] {
        let (moved, action, consumed) = press_key(state, MOD_NONE, evdev_code);
        assert_eq!(action, DesktopAction::None);
        assert!(consumed, "a locked screen keeps every key it is given");
        assert_eq!(forecast_view(&moved).selected, expected);
        state = moved;
    }

    let (turned, _, _) = press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
    assert!(
        forecast_view(&turned).days,
        "the arrows across change the span"
    );
    let (turned, _, _) = press_key(turned, MOD_NONE, UP_EVDEV_CODE);
    assert!(!forecast_view(&turned).days);

    let (tabbed, _, _) = press_key(turned, MOD_NONE, TAB_EVDEV_CODE);
    assert_eq!(forecast_view(&tabbed).reading, LockForecastReading::Chance);
    let (tabbed, _, _) = press_key(tabbed, MOD_NONE, TAB_EVDEV_CODE);
    assert_eq!(
        forecast_view(&tabbed).reading,
        LockForecastReading::Rainfall
    );
    let (tabbed, _, _) = press_key(tabbed, MOD_NONE, TAB_EVDEV_CODE);
    assert_eq!(forecast_view(&tabbed).reading, LockForecastReading::Degrees);

    assert_eq!(lock_of(&tabbed).typed, 0);
    assert_eq!(lock_secret_length(), 0);

    // A key held with a modifier is somebody's shortcut, and the screen
    // swallows it exactly as it always did rather than working the card.
    let with_super = MOD_SUPER;
    let (shortcut, action, consumed) = press_key(tabbed, with_super, RIGHT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert_eq!(forecast_view(&shortcut).selected, None);
}

#[test]
fn the_passphrase_still_reaches_the_broker_from_a_screen_carrying_a_card() {
    let state = locked_with_weather();
    let state = press_weather(state, LockForecastControl::Days);
    let state = press_weather(state, LockForecastControl::Cell(1));
    let (state, _, _) = press_key(state, MOD_NONE, TAB_EVDEV_CODE);

    let state = type_passphrase(state, "seed");
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::RespondSession {
            attempt: 0,
            prompt: 1,
            response: SessionResponse::copy_of("seed").unwrap(),
        },
        "the card must not have taken one character of the passphrase"
    );
    let unlocked = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&unlocked).locked());
    assert!(lock_forecast_card(&unlocked).is_none());
}

#[test]
fn the_strip_never_walks_past_the_forecast_it_is_reading() {
    let state = locked_with_weather();
    let report = lock_forecast().expect("the fixture holds a forecast");
    let mut state = state;
    for _ in 0..8 {
        state = press_weather(state, LockForecastControl::Later);
    }
    assert_eq!(
        forecast_view(&state).first as usize,
        report.hours.len() - LOCK_FORECAST_CELLS,
        "the last page still ends at the last hour"
    );
    for _ in 0..8 {
        state = press_weather(state, LockForecastControl::Earlier);
    }
    assert_eq!(forecast_view(&state).first, 0);

    let (scrolled, action) = pointer_event(
        {
            let mut at = state.clone();
            at.pointer = center_of(weather_layout(&state).cells[2]);
            at
        },
        DesktopEvent::PointerAxis { vertical: 1.0 },
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(forecast_view(&scrolled).first, 5);
    let (scrolled, _) = pointer_event(scrolled, DesktopEvent::PointerAxis { vertical: -1.0 });
    assert_eq!(forecast_view(&scrolled).first, 0);
}

#[test]
fn a_generation_comes_back_to_a_card_it_has_read_for_itself() {
    // LockForecastView travels in serialized state while the forecast data does not, so settling
    // must reconcile an inherited view against the newly read forecast (like passphrase length).
    let state = locked_with_weather();
    let mut state = state;
    update_generation_state(&mut state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.forecast = LockForecastView {
                days: false,
                first: 200,
                selected: Some(240),
                reading: LockForecastReading::Rainfall,
            };
        }
    });
    let state = migrate_state(state);
    let view = forecast_view(&state);
    let report = lock_forecast().expect("the fixture holds a forecast");
    assert_eq!(
        view.first as usize,
        report.hours.len() - LOCK_FORECAST_CELLS
    );
    assert_eq!(
        view.selected, None,
        "an hour the forecast no longer reaches is forgotten rather than moved to          some other hour nobody chose"
    );
    assert_eq!(
        view.reading,
        LockForecastReading::Rainfall,
        "which number is being read is the one part of the walk worth keeping"
    );

    hold_lock_forecast(None);
    let state = migrate_state(state);
    assert_eq!(forecast_view(&state), LockForecastView::default());
    assert!(lock_forecast_card(&state).is_none());
}

/// Hand-written JSON matching the on-disk publisher contract (not derived from Rust structs) so
/// schema drift fails tests loudly rather than silently dropping the card.
fn published_forecast(noon: i64) -> serde_json::Value {
    let ms = |seconds: i64| seconds * 1000;
    serde_json::json!({
        "schema": 1,
        "title": "Sky",
        "content": {
            "kind": "forecast",
            "place": "Berlin",
            "stated_at_ms": ms(noon - 300),
            "utc_offset_seconds": 7_200,
            "now": { "at_ms": ms(noon), "sky": "clear", "temperature_c": 15.0 },
            "observed": {
                "at_ms": ms(noon - 300),
                "sky": "rain",
                "temperature_c": 14.25,
                "feels_like_c": 12.5,
                "wind_kmh": 11.6,
                "wind_from_degrees": 280.0
            },
            "hours": [
                { "at_ms": ms(noon - 7_200), "sky": "clear", "temperature_c": 9.0 },
                {
                    "at_ms": ms(noon), "sky": "rain", "temperature_c": 14.0,
                    "precipitation_chance_percent": 60.0, "precipitation_mm": 0.4
                },
                {
                    "at_ms": ms(noon + 3_600), "sky": "overcast", "daylight": false,
                    "temperature_c": 15.0, "precipitation_chance_percent": 20.0,
                    "precipitation_mm": 0.0
                }
            ],
            "days": [
                {
                    "at_ms": ms(noon - 12 * 3_600), "sky": "rain", "high_c": 16.0, "low_c": 8.0,
                    "precipitation_mm": 2.1, "precipitation_chance_percent": 70.0
                },
                { "at_ms": ms(noon + 12 * 3_600), "sky": "partly_cloudy", "high_c": 18.0, "low_c": 9.0 }
            ]
        }
    })
}

fn forecast_of(document: &serde_json::Value) -> Option<crate::lock_card::Forecast> {
    let document: crate::lock_card::Document = serde_json::from_value(document.clone()).ok()?;
    if !document.valid("any-publisher") {
        return None;
    }
    match document.content {
        crate::lock_card::Content::Forecast(forecast) => Some(*forecast),
        crate::lock_card::Content::Status { .. } => None,
    }
}

#[test]
fn forecast_language_changes_rebuild_cached_words_and_preserve_published_values_and_controls() {
    use seeddesk_locale::{Language, Region};
    let mut state = desk_state();
    refresh_locale(&state);
    let noon = 1_757_073_600_i64;
    let mut forecast = forecast_of(&published_forecast(noon)).expect("valid forecast");
    forecast.place = "München {count}".into();
    let original = forecast.clone();
    hold_published_lock_forecast("Weather {time}", &forecast, noon);
    let card = rect(0, 0, lock_forecast_width(), lock_forecast_height());
    let checked_controls = |report: &LockForecastReport| {
        let controls = lock_forecast_controls(&lock_forecast_layout(card));
        for (control, rectangle) in &controls {
            assert!(
                rectangle.x >= card.x
                    && rectangle.y >= card.y
                    && rectangle.right() <= card.right()
                    && rectangle.bottom() <= card.bottom(),
                "{control:?} leaves the forecast plate: {rectangle:?} in {card:?}"
            );
            if matches!(
                control,
                LockForecastControl::Hours
                    | LockForecastControl::Days
                    | LockForecastControl::Reading(_)
            ) {
                assert!(
                    text_width(
                        detail_font(),
                        &control.label(report, LockForecastView::default())
                    ) + lock_forecast_control_padding() * 2
                        <= rectangle.width,
                    "{control:?} has room for its complete localized label"
                );
            }
        }
        controls
    };
    let english = lock_forecast().unwrap();
    let controls = checked_controls(&english);
    assert_eq!(english.now.caption, "Reading");
    assert_eq!(english.age, "5 minutes ago");

    update_persistent_state(&mut state, |saved| {
        saved.locale.language = Language::German;
        saved.locale.language_selected = true;
        saved.locale.region = Some(Region::Germany);
    });
    refresh_locale(&state);
    refresh_lock_forecast();
    let german = lock_forecast().unwrap();
    assert_eq!(german.title, "Weather {time}");
    assert_eq!(german.place, "München {count}");
    assert_eq!(german.now.caption, "Messung");
    assert_eq!(german.age, "vor 5 Minuten");
    assert_eq!(german.now.when, "Messung vor 5 Minuten");
    assert!(german.hours[0].when.starts_with("Heute "));
    assert_eq!(german.now.sky.description(), "Regen");
    assert_eq!(german.days[0].value(LockForecastReading::Rainfall), "2,1");
    assert_eq!(checked_controls(&german), controls);
    assert_eq!(
        forecast, original,
        "presentation never rewrites the published values"
    );

    update_persistent_state(&mut state, |saved| {
        saved.locale.language = Language::English
    });
    refresh_locale(&state);
    refresh_lock_forecast();
    let mixed = lock_forecast().unwrap();
    assert_eq!(mixed.now.caption, "Reading");
    assert_eq!(mixed.age, "5 minutes ago");
    assert_eq!(mixed.days[0].value(LockForecastReading::Rainfall), "2,1");
    assert_eq!(checked_controls(&mixed), controls);
    release_lock_forecast();
    refresh_locale(&desk_state());
}

#[test]
fn the_card_reads_the_published_forecast_format() {
    let noon = 1_757_073_600_i64;
    let document = published_forecast(noon);
    let forecast = forecast_of(&document).expect("a valid forecast card");
    let report =
        lock_forecast_from_forecast(&forecast, noon).expect("the document describes weather");
    assert_eq!(report.place, "Berlin");
    assert_eq!(report.age, "5 minutes ago");
    assert_eq!(report.now.caption, "Reading");
    assert_eq!(report.now.when, "Reading 5 minutes ago");
    assert!(
        lock_forecast_detail_line(&report, LockForecastView::default())
            .starts_with("Reading 5 minutes ago")
    );
    assert_eq!(
        report.now.sky,
        LockSky::Rain,
        "a recent measurement is preferred to the forecast's own present"
    );
    assert_eq!(report.now.temperature, Some(14.25));
    assert_eq!(report.now_detail, "feels 13\u{b0} \u{b7} 12 km/h W");
    // The hour that is already over is not offered; the one still running is
    // the first of them.
    assert_eq!(report.hours.len(), 2);
    assert_eq!(report.hours[0].caption, "14");
    assert_eq!(report.hours[0].when, "Today 14:00");
    assert_eq!(report.hours[0].sky, LockSky::Rain);
    assert!(
        report.hours[0].daylight,
        "daylight is assumed unless stated"
    );
    assert!(
        !report.hours[1].daylight,
        "a publisher's stated night is drawn as night"
    );
    assert_eq!(
        report.hours[0].value(LockForecastReading::Degrees),
        "14\u{b0}"
    );
    assert_eq!(report.hours[0].value(LockForecastReading::Chance), "60%");
    assert_eq!(report.hours[0].value(LockForecastReading::Rainfall), "0.4");
    assert_eq!(
        report.hours[1].value(LockForecastReading::Chance),
        "20%",
        "a stated nought is a measurement and never a dash"
    );
    assert_eq!(report.days.len(), 2);
    assert_eq!(report.days[0].caption, "Today");
    assert_eq!(report.days[0].when, "Today");
    assert_eq!(report.days[1].when, "Tomorrow");
    assert_eq!(
        report.days[0].value(LockForecastReading::Degrees),
        "16\u{b0}"
    );
    assert_eq!(
        report.days[1].value(LockForecastReading::Rainfall),
        "\u{2014}",
        "a day that stated no rainfall is drawn as a dash"
    );

    // An old measurement gives way to the forecast's own present.
    let stale = lock_forecast_from_forecast(&forecast, noon + 7 * 3_600).expect("hours ahead");
    assert_eq!(stale.now.sky, LockSky::Clear);
    assert_eq!(stale.now.when, "Reading 7 hours ago");

    // A forecast describing a week that is over is none of what the sky is
    // doing.
    assert!(lock_forecast_from_forecast(&forecast, noon + 40 * 24 * 3_600).is_none());

    // Strict validation: unknown fields, multi-line place strings, and invalid UTC offsets cause
    // the entire document to be rejected rather than partially parsed.
    let mut unknown = document.clone();
    unknown["content"]["now"]["humidity_percent"] = serde_json::json!(80.0);
    assert!(forecast_of(&unknown).is_none());
    let mut spoofed = document.clone();
    spoofed["content"]["place"] = serde_json::json!("Berlin\u{202e}nilreB");
    assert!(forecast_of(&spoofed).is_none());
    let mut adrift = document.clone();
    adrift["content"]["utc_offset_seconds"] = serde_json::json!(19 * 3_600);
    assert!(forecast_of(&adrift).is_none());
    let mut endless = document;
    endless["content"]["hours"] = serde_json::Value::Array(
        (0..=crate::lock_card::MAX_FORECAST_HOURS)
            .map(|index| serde_json::json!({ "at_ms": (noon + index as i64 * 3_600) * 1000 }))
            .collect(),
    );
    assert!(forecast_of(&endless).is_none());
}

/// Software-renders an output matching the broker renderer and VM screendump: protocol lists
/// elements front-to-back (each image counting solids in front) with premultiplied source-over
/// blending.
fn painted_output(state: &DesktopState, output: Rect) -> Vec<[u8; 4]> {
    let width = usize::try_from(output.width).expect("a display is not that wide");
    let height = usize::try_from(output.height).expect("a display is not that tall");
    let mut frame = vec![[0, 0, 0, 255]; width * height];
    let pixels = |rectangle: SceneRect| {
        (
            rectangle.x / SCENE_UNITS_PER_PIXEL - output.x,
            rectangle.y / SCENE_UNITS_PER_PIXEL - output.y,
            rectangle.width / SCENE_UNITS_PER_PIXEL,
            rectangle.height / SCENE_UNITS_PER_PIXEL,
        )
    };
    // One ordering key per primitive: a solid at front-to-back index `index`,
    // and an image standing immediately behind the solid it names.
    let mut order = state
        .scene
        .iter()
        .enumerate()
        .map(|(index, element)| (index as i64 * 2, Ok(element)))
        .chain(state.scene_rasters.iter().map(|element| {
            (
                i64::from(element.solid_elements_before) * 2 - 1,
                Err(element),
            )
        }))
        .collect::<Vec<_>>();
    order.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    let mut paint = |x: i32, y: i32, source: [u8; 4]| {
        if x < 0 || y < 0 || x >= output.width || y >= output.height {
            return;
        }
        let index = y as usize * width + x as usize;
        blend_premultiplied_pixel(&mut frame[index], source);
    };
    for (_, primitive) in order {
        match primitive {
            Ok(element) => {
                let (x, y, w, h) = pixels(element.rectangle);
                for row in 0..h {
                    for column in 0..w {
                        paint(x + column, y + row, element.rgba);
                    }
                }
            }
            Err(element) => {
                let (x, y, w, h) = pixels(element.rectangle);
                let image = &element.image;
                for row in 0..h.min(i32::try_from(image.height).unwrap_or(0)) {
                    for column in 0..w.min(i32::try_from(image.width).unwrap_or(0)) {
                        let at = (row as usize * image.width as usize + column as usize) * 4;
                        let Some(source) = image.pixels.get(at..at + 4) else {
                            continue;
                        };
                        paint(
                            x + column,
                            y + row,
                            [source[0], source[1], source[2], source[3]],
                        );
                    }
                }
            }
        }
    }
    frame
}

fn tone_count(frame: &[[u8; 4]], tone: [u8; 4], tolerance: i32) -> usize {
    frame
        .iter()
        .filter(|pixel| {
            (0..3).all(|channel| {
                (i32::from(pixel[channel]) - i32::from(tone[channel])).abs() <= tolerance
            })
        })
        .count()
}

#[test]
fn the_card_leaves_the_curtain_the_cover_the_lab_measures_it_by() {
    // Mirrors the VM lab's 1280x800 lock screendump check (>=90% exact curtain tone, near-zero
    // menu-bar tone) so oversized cards or bar-tone bleed fail in seconds instead of multi-hour VM
    // runs.
    hold_lock_forecast(Some(sample_forecast()));
    let mut state = locked_state();
    state.outputs = vec![rect(0, 0, 1_280, 800)];
    rehome_displays(&mut state);
    state.pointer = Point { x: 40.0, y: 40.0 };
    let state = migrate_state(state);
    let output = state.outputs[0];
    let card = lock_forecast_card(&state).expect("this display holds a card");

    let frame = painted_output(&state, output);
    let whole = frame.len();
    let curtain = tone_count(&frame, curtain_rgba(), 2);
    assert!(
        curtain * 10 > whole * 9,
        "only {curtain} of {whole} pixels are still the curtain, and the lab refuses a \
         curtain covering less than nine tenths of the display"
    );
    let bar = tone_count(&frame, bar_rgba(), 2);
    assert!(
        bar < 500,
        "{bar} pixels of the locked screen carry a menu bar's own tone, which is what \
         the lab counts to decide a bar is still standing behind the curtain"
    );

    // The card's background plate keeps glyph anti-aliasing off the curtain so blended edge pixels
    // do not fall into the menu-bar tone tolerance band.
    assert!(
        state
            .scene
            .iter()
            .any(|element| element.rgba == lock_forecast_rgba()
                && element.rectangle.fits(card)
                && element.rectangle.width >= units(card.width - lock_field_border() * 2)),
        "the card must stand on an opaque plate"
    );
    for rectangle in state
        .scene
        .iter()
        .map(|element| element.rectangle)
        .chain(state.scene_rasters.iter().map(|element| element.rectangle))
        // The curtain is the one thing that lies under the card rather than
        // over it, and it covers the whole screen by definition.
        .filter(|rectangle| {
            rectangle.width < units(output.width) || rectangle.height < units(output.height)
        })
    {
        assert!(
            !rectangle.intersects(card) || rectangle.fits(card),
            "something the lock screen draws hangs over the edge of the card's plate"
        );
    }
}

#[test]
fn the_cards_words_cost_one_image_each_and_still_fit_the_widest_display() {
    hold_lock_forecast(Some(sample_forecast()));
    let base = locked_state();
    for scale_percent in scale_steps() {
        let mut state = base.clone();
        state.outputs = vec![rect(0, 0, 1_920, 1_080)];
        rehome_displays(&mut state);
        state.displays[0].scale_percent = scale_percent;
        state.pointer = Point { x: 40.0, y: 40.0 };
        let state = migrate_state(state);
        // Broker rejects oversized scenes outright, so the detail ladder must find a fitting rung
        // at every supported display scale or the user is locked out.
        let busiest = busiest_display_primitives(
            &state.scene,
            &state.scene_rasters,
            &state.background,
            &state.background_rasters,
            &state.outputs,
        );
        assert!(
            busiest <= MAX_SCENE_ELEMENTS,
            "the locked screen hands one display {busiest} primitives at {scale_percent}%"
        );
        assert!(state.scene_rasters.len() <= MAX_RASTER_SCENE_ELEMENTS);
        let bytes = state
            .scene_rasters
            .iter()
            .map(|element| element.image.pixels.len())
            .sum::<usize>();
        assert!(
            bytes <= MAX_DESKTOP_RASTER_BYTES,
            "the locked screen's images weigh {bytes} bytes at {scale_percent}%"
        );
        assert!(
            lock_layout(state.outputs[0]).is_some_and(|layout| layout.forecast.is_some()),
            "a display this size holds the card at {scale_percent}%"
        );
        if scale_percent <= 150 {
            // At normal scales (<=150%), card labels must render as textured quads (scene_rasters)
            // rather than hundreds of solid coverage runs, keeping per-keystroke lock recomposition
            // cheap.
            assert!(
                state.scene_rasters.len() >= 10,
                "the card's labels must travel as images at {scale_percent}%, not as runs"
            );
        }
    }
}

#[test]
fn an_inspector_is_told_what_every_control_on_the_card_is() {
    let state = locked_with_weather();
    let card = lock_forecast_card(&state).expect("the card must be standing");
    let layout = lock_forecast_layout(card);
    for (control, box_rectangle) in lock_forecast_controls(&layout) {
        let mut at = state.clone();
        at.pointer = center_of(box_rectangle);
        let inspection = shell_widget_inspection(&at).expect("the shell owns a locked screen");
        let labels = inspection
            .nodes
            .iter()
            .map(|node| node.label.clone())
            .collect::<Vec<_>>();
        assert!(
            labels.iter().any(|label| label == "Lock screen"),
            "every part of a locked screen is inside the lock screen: {labels:?}"
        );
        let report = lock_forecast().expect("the fixture holds a forecast");
        assert!(
            labels.iter().any(|label| *label == report.title),
            "the card is named by its publisher's title: {labels:?}"
        );
        let expected = control.label(&report, forecast_view(&state));
        assert_eq!(
            inspection.nodes.last().map(|node| node.label.clone()),
            Some(expected.clone()),
            "the innermost thing under the pointer is {expected}"
        );
        assert!(
            inspection
                .nodes
                .last()
                .is_some_and(|node| node.interactive && node.role == "button"),
            "a control that changes the card is a control somebody can press"
        );
    }
}

#[test]
fn the_lock_carries_its_forecast_view_under_the_name_it_was_migrated_with() {
    // Reloads deserialize Lock with unknown fields refused, so LockForecastView's serialized field
    // name must remain backwards-compatible across generations.
    let lock = Lock {
        forecast: LockForecastView {
            days: true,
            first: 2,
            ..LockForecastView::default()
        },
        ..Lock::default()
    };
    let written = serde_json::to_value(lock).expect("a lock serializes");
    assert_eq!(written["weather"]["days"], serde_json::json!(true));
    assert!(written.get("forecast").is_none(), "{written}");
    let read: Lock = serde_json::from_value(written).expect("the same name reads back");
    assert_eq!(read, lock);
}

#[test]
fn a_present_forecast_reading_names_its_own_time() {
    let noon = 1_757_073_600_i64;
    let mut forecast = forecast_of(&published_forecast(noon)).unwrap();
    forecast.observed = None;
    forecast.now.at_ms = ((noon - 2 * 86_400) * 1000) as u64;
    forecast.stated_at_ms = (noon * 1000) as u64;
    let report = lock_forecast_from_forecast(&forecast, noon).unwrap();
    assert_eq!(report.age, "just now");
    assert_eq!(report.now.when, "Reading 2 days ago");
    assert_eq!(report.now.temperature, Some(15.0));
    assert_eq!(report.hours[0].when, "Today 14:00");
    assert_eq!(report.days[1].when, "Tomorrow");
    assert_eq!(
        lock_forecast_detail_line(&report, LockForecastView::default()),
        "Reading 2 days ago"
    );
    forecast.now.at_ms = ((noon + 90 * 60) * 1000) as u64;
    assert_eq!(
        lock_forecast_from_forecast(&forecast, noon)
            .unwrap()
            .now
            .when,
        "Reading for Today 15:30"
    );
    forecast.now.at_ms = ((noon + 25 * 3_600 + 15 * 60) * 1000) as u64;
    assert_eq!(
        lock_forecast_from_forecast(&forecast, noon)
            .unwrap()
            .now
            .when,
        "Reading for Tomorrow 15:15"
    );
}
