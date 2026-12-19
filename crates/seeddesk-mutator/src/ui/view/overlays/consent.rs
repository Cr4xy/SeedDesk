use super::*;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::SCROLLBAR_GRIP;

/// Measured text in one approval body. Its scrollbar is transient and never
/// enters a frozen proposal or the identity attested by a presented frame.
pub(crate) struct ApprovalBody {
    pub(crate) viewport: Area,
    pub(crate) scrollbar: Scrollbar,
    pub(crate) lines: Vec<(String, i32, f32, Color)>,
    /// How many of the first lines are the card's title, measured and drawn
    /// in the theme's heading face.
    pub(crate) heading_lines: usize,
}
impl ApprovalBody {
    pub(crate) fn viewport(card: Area, footer: Area) -> Area {
        let padding = 24;
        Area {
            x: card.x + padding,
            y: card.y + padding,
            width: (card.width - padding * 2 - scrollbar_width() - SCROLLBAR_GRIP * 2 - 8).max(1),
            height: (footer.y - 12 - card.y - padding).max(0),
        }
    }
    pub(crate) fn new(
        font: &Font,
        viewport: Area,
        paragraphs: Vec<(String, f32, i32, Color)>,
        scroll: i32,
    ) -> Self {
        Self::headed(font, viewport, 0, paragraphs, scroll)
    }
    pub(crate) fn headed(
        font: &Font,
        viewport: Area,
        headings: usize,
        paragraphs: Vec<(String, f32, i32, Color)>,
        scroll: i32,
    ) -> Self {
        let mut lines = Vec::new();
        let mut heading_lines = 0;
        let mut top = 0_i32;
        for (index, (text, size, stride, color)) in paragraphs.into_iter().enumerate() {
            let face = if index < headings {
                font.heading()
            } else {
                font
            };
            let wrapped = if text.is_empty() {
                vec![String::new()]
            } else {
                wrap_text(face, &text, viewport.width, size)
            };
            for line in wrapped {
                if index < headings {
                    heading_lines += 1;
                }
                lines.push((line, top + size.ceil() as i32, size, color));
                top = top.saturating_add(stride.max(size.ceil() as i32 + 2));
            }
            top = top.saturating_add(4);
        }
        let total = top;
        let scrollbar = Scrollbar {
            x: viewport.x + viewport.width + 8 + SCROLLBAR_GRIP,
            track_top: viewport.y,
            track_height: viewport.height,
            total: i64::from(total),
            visible: i64::from(viewport.height),
            offset: i64::from(scroll.clamp(0, (total - viewport.height).max(0))),
        };
        Self {
            viewport,
            scrollbar,
            lines,
            heading_lines,
        }
    }
    pub(crate) fn render(&self, canvas: &mut Canvas<'_>, font: &Font) {
        canvas.clipped(self.viewport, |canvas| {
            for (index, (text, baseline, size, color)) in self.lines.iter().enumerate() {
                let baseline = self.viewport.y + baseline - self.scrollbar.offset as i32;
                if baseline >= self.viewport.y
                    && baseline - size.ceil() as i32 <= self.viewport.y + self.viewport.height
                {
                    let face = if index < self.heading_lines {
                        font.heading()
                    } else {
                        font
                    };
                    draw_text(canvas, face, self.viewport.x, baseline, text, *size, *color);
                }
            }
        });
        draw_scrollbar(canvas, self.scrollbar);
    }
}

pub(crate) const DIAGNOSTIC_CONSENT_CARD_MAX_WIDTH: i32 = 680;
const DIAGNOSTIC_CONSENT_CARD_MAX_HEIGHT: i32 = 500;
const DIAGNOSTIC_CONSENT_MARGIN: i32 = 24;
const DIAGNOSTIC_CONSENT_PADDING: i32 = 24;
const DIAGNOSTIC_CONSENT_BUTTON_GAP: i32 = 10;
/// The card that asks whether one chat's agent may prepare another. It is
/// taller than the diagnostic card because the opening the new chat would be
/// started from is read on it, and the answer depends on that text.
const PREPARED_CHAT_CONSENT_CARD_MAX_WIDTH: i32 = 760;
const PREPARED_CHAT_CONSENT_CARD_MAX_HEIGHT: i32 = 560;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DiagnosticConsentLayout {
    pub(crate) card: Area,
    pub(crate) review: Area,
    pub(crate) share: Area,
    pub(crate) deny: Area,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SoakConsentLayout {
    pub(crate) card: Area,
    pub(crate) start: Area,
    pub(crate) deny: Area,
}

pub(crate) fn diagnostic_consent_layout(width: u32, height: u32) -> DiagnosticConsentLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    // The permission card belongs to the trusted window, not to the chat
    // content column. Let it cover the sidebar so every requested scope and
    // destination remains legible even at the minimum window size.
    let available_width = width.saturating_sub(DIAGNOSTIC_CONSENT_MARGIN * 2);
    let card_width = available_width.clamp(320, DIAGNOSTIC_CONSENT_CARD_MAX_WIDTH);
    let available_height = height.saturating_sub(DIAGNOSTIC_CONSENT_MARGIN * 2);
    let card_height = available_height.clamp(360, DIAGNOSTIC_CONSENT_CARD_MAX_HEIGHT);
    let card = Area {
        x: (width.saturating_sub(card_width)) / 2,
        y: (height.saturating_sub(card_height)) / 2,
        width: card_width,
        height: card_height,
    };
    let theme = mutator_theme();
    let button_height = theme.metric(theme.spacing().overlays.diagnostic_consent_button_height);
    let buttons_width = card
        .width
        .saturating_sub(DIAGNOSTIC_CONSENT_PADDING * 2)
        .saturating_sub(DIAGNOSTIC_CONSENT_BUTTON_GAP * 2);
    let button_width = buttons_width / 3;
    let button_y = card.y + card.height - DIAGNOSTIC_CONSENT_PADDING - button_height;
    let review = Area {
        x: card.x + DIAGNOSTIC_CONSENT_PADDING,
        y: button_y,
        width: button_width,
        height: button_height,
    };
    let share = Area {
        x: review.x + review.width + DIAGNOSTIC_CONSENT_BUTTON_GAP,
        ..review
    };
    let deny = Area {
        x: share.x + share.width + DIAGNOSTIC_CONSENT_BUTTON_GAP,
        width: card.x + card.width
            - DIAGNOSTIC_CONSENT_PADDING
            - (share.x + share.width + DIAGNOSTIC_CONSENT_BUTTON_GAP),
        ..review
    };
    DiagnosticConsentLayout {
        card,
        review,
        share,
        deny,
    }
}

pub(crate) fn soak_consent_layout(width: u32, height: u32) -> SoakConsentLayout {
    let diagnostic = diagnostic_consent_layout(width, height);
    SoakConsentLayout {
        card: diagnostic.card,
        start: Area {
            x: diagnostic.review.x,
            y: diagnostic.review.y,
            width: diagnostic.share.x + diagnostic.share.width - diagnostic.review.x,
            height: diagnostic.review.height,
        },
        deny: diagnostic.deny,
    }
}

pub(crate) struct PreparedChatConsentLayout {
    pub(crate) card: Area,
    pub(crate) create: Area,
    pub(crate) cancel: Area,
}

/// The card belongs to the trusted window, but leaves the sidebar visible and pointer-live so
/// attention markers for this and other chats stay reachable.
pub(crate) fn prepared_chat_consent_layout(
    sidebar: i32,
    width: u32,
    height: u32,
) -> PreparedChatConsentLayout {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let content_width = width.saturating_sub(sidebar).max(1);
    let available_width = content_width.saturating_sub(DIAGNOSTIC_CONSENT_MARGIN * 2);
    let card_width = available_width.clamp(1, PREPARED_CHAT_CONSENT_CARD_MAX_WIDTH);
    let available_height = height.saturating_sub(DIAGNOSTIC_CONSENT_MARGIN * 2);
    let card_height = available_height.clamp(360, PREPARED_CHAT_CONSENT_CARD_MAX_HEIGHT);
    let card = Area {
        x: sidebar + (content_width.saturating_sub(card_width)) / 2,
        y: (height.saturating_sub(card_height)) / 2,
        width: card_width,
        height: card_height,
    };
    let theme = mutator_theme();
    let button_height = theme.metric(theme.spacing().overlays.diagnostic_consent_button_height);
    let buttons_width = card
        .width
        .saturating_sub(DIAGNOSTIC_CONSENT_PADDING * 2)
        .saturating_sub(DIAGNOSTIC_CONSENT_BUTTON_GAP);
    let button_width = buttons_width / 2;
    let button_y = card.y + card.height - DIAGNOSTIC_CONSENT_PADDING - button_height;
    let create = Area {
        x: card.x + DIAGNOSTIC_CONSENT_PADDING,
        y: button_y,
        width: button_width,
        height: button_height,
    };
    let cancel = Area {
        x: create.x + create.width + DIAGNOSTIC_CONSENT_BUTTON_GAP,
        width: card.x + card.width
            - DIAGNOSTIC_CONSENT_PADDING
            - (create.x + create.width + DIAGNOSTIC_CONSENT_BUTTON_GAP),
        ..create
    };
    PreparedChatConsentLayout {
        card,
        create,
        cancel,
    }
}

pub(crate) fn prepared_chat_consent_key_target(keysym: Keysym) -> Option<ClickTarget> {
    match keysym {
        // Deliberately no keyboard approval shortcut; requests can appear while typing.
        Keysym::Escape => Some(ClickTarget::CancelPreparedChat),
        _ => None,
    }
}

pub(crate) fn diagnostic_consent_key_target(keysym: Keysym) -> Option<ClickTarget> {
    match keysym {
        Keysym::r | Keysym::R => Some(ClickTarget::ReviewDiagnostic),
        Keysym::d | Keysym::D => Some(ClickTarget::DenyDiagnostic),
        // Sharing deliberately has no single-keystroke path: a request may
        // appear while the user is typing into the chat underneath it.
        _ => None,
    }
}

pub(crate) fn soak_consent_key_target(keysym: Keysym) -> Option<ClickTarget> {
    // Starting is intentionally pointer-only: the expensive request may
    // appear over text the person is already typing. Escape only denies.
    (keysym == Keysym::Escape).then_some(ClickTarget::DenySoak)
}

pub(crate) fn render_soak_consent(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    consent: &SoakConsentWire,
    presented: bool,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = theme.typography();
    let detail_size = theme.text(typography.overlays.consent_detail);
    let detail_color = theme.color(palette.overlays.consent_detail);
    let digest_size = theme.text(typography.overlays.consent_digest);
    let digest_color = theme.color(palette.overlays.consent_digest);
    let button_size = theme.text(typography.overlays.consent_button_label);
    let button_label_color = theme.color(palette.overlays.consent_button_label);
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        0,
        0,
        pixel_width,
        pixel_height,
        theme.veil(palette.card.modal_veil),
    );
    let layout = soak_consent_layout(width, height);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::trusted_card());
    let left = card.x + DIAGNOSTIC_CONSENT_PADDING;
    let text_width_limit = card.width - DIAGNOSTIC_CONSENT_PADDING * 2;
    draw_text(
        canvas,
        font.heading(),
        left,
        card.y + 36,
        panel_text("p0698"),
        theme.text(typography.card.trusted_title),
        theme.color(palette.card.trusted_title),
    );
    draw_text(
        canvas,
        font,
        left,
        card.y + 59,
        panel_text("p0699"),
        theme.text(typography.overlays.consent_subtitle),
        theme.color(palette.card.trusted_notice),
    );
    let details = [
        panel_format("p0700", &[("value0", &consent.source_commit)]),
        panel_format(
            "p0701",
            &[
                ("value0", &format!("{}", consent.runs)),
                ("value1", &format!("{}", consent.stagger_seconds)),
                ("value2", &format!("{}", consent.max_concurrent_runs)),
            ],
        ),
        panel_format(
            "p0702",
            &[
                ("value0", &format!("{}", consent.cargo_jobs_per_run)),
                ("value1", &format!("{}", consent.test_threads_per_run)),
            ],
        ),
        panel_text("p0703").to_owned(),
        panel_format("p0704", &[("value0", &consent.profile_mode)]),
        panel_text("p0705").to_owned(),
        panel_format(
            "p0706",
            &[(
                "value0",
                &manager_event_timestamp(consent.requested_unix_ms),
            )],
        ),
    ];
    let mut row = 0_i32;
    for detail in details {
        for line in wrap_text(font, &detail, text_width_limit, detail_size)
            .into_iter()
            .take(2)
        {
            draw_text(
                canvas,
                font,
                left,
                card.y + 82 + row * 15,
                &line,
                detail_size,
                detail_color,
            );
            row += 1;
        }
    }
    draw_text(
        canvas,
        font,
        left,
        card.y + 292,
        panel_text("p0707"),
        theme.text(typography.overlays.consent_label),
        theme.color(palette.overlays.consent_label),
    );
    let boundary = consent.digest.len().min(32);
    for (offset, digest) in [&consent.digest[..boundary], &consent.digest[boundary..]]
        .into_iter()
        .enumerate()
    {
        draw_text(
            canvas,
            font,
            left,
            card.y + 308 + i32::try_from(offset).unwrap_or(0) * 16,
            digest,
            digest_size,
            digest_color,
        );
    }
    draw_text(
        canvas,
        font,
        left,
        layout.start.y - 14,
        if presented {
            panel_text("p0708")
        } else {
            panel_text("p0709")
        },
        theme.text(typography.overlays.consent_hint),
        theme.color(palette.overlays.consent_hint),
    );
    for (area, label, color) in [
        (
            layout.start,
            if presented {
                panel_text("p0710")
            } else {
                panel_text("p0297")
            },
            theme.color(if presented {
                palette.overlays.soak_start
            } else {
                palette.overlays.consent_preparing
            }),
        ),
        (
            layout.deny,
            panel_text("p0711"),
            theme.color(palette.overlays.consent_deny),
        ),
    ] {
        draw_skinned_button(
            canvas,
            font,
            area,
            &looks::overlays::consent_button(color),
            State::REST,
            area.y + 25,
            label,
            button_size,
            button_label_color,
        );
    }
}

pub(crate) fn render_diagnostic_consent(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    consent: &DiagnosticConsentWire,
    presented: bool,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = theme.typography();
    let subtitle_size = theme.text(typography.overlays.consent_subtitle);
    let notice_color = theme.color(palette.card.trusted_notice);
    let detail_size = theme.text(typography.overlays.consent_detail);
    let detail_color = theme.color(palette.overlays.consent_detail);
    let digest_size = theme.text(typography.overlays.consent_digest);
    let digest_color = theme.color(palette.overlays.consent_digest);
    let button_size = theme.text(typography.overlays.consent_button_label);
    let button_label_color = theme.color(palette.overlays.consent_button_label);
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        0,
        0,
        pixel_width,
        pixel_height,
        theme.veil(palette.card.modal_veil),
    );
    let layout = diagnostic_consent_layout(width, height);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::overlays::diagnostic_card());
    let left = card.x + DIAGNOSTIC_CONSENT_PADDING;
    let text_width_limit = card.width - DIAGNOSTIC_CONSENT_PADDING * 2;
    draw_text(
        canvas,
        font.heading(),
        left,
        card.y + 36,
        panel_text("p0712"),
        theme.text(typography.card.trusted_title),
        theme.color(palette.overlays.diagnostic_heading),
    );
    draw_text(
        canvas,
        font,
        left,
        card.y + 59,
        panel_text("p0713"),
        subtitle_size,
        notice_color,
    );
    draw_text(
        canvas,
        font,
        left,
        card.y + 75,
        panel_text("p0714"),
        subtitle_size,
        notice_color,
    );
    let mut details = Vec::new();
    for detail in [
        super::super::panels_localization::format_with_heading(
            "p0715",
            &[("value0", &consent.source)],
            "consent.request_source_heading",
        ),
        super::super::panels_localization::format_with_heading(
            "p0716",
            &[("value0", &consent.reason)],
            "consent.request_reason_heading",
        ),
    ] {
        details.extend(
            wrap_text(font, &detail, text_width_limit, detail_size)
                .into_iter()
                .take(2),
        );
    }
    for detail in [
        super::super::panels_localization::format_with_heading(
            "p0717",
            &[("value0", &consent.scope)],
            "consent.scope_heading",
        ),
        super::super::panels_localization::format_with_heading(
            "p0718",
            &[("value0", &consent.destination)],
            "consent.destination_heading",
        ),
        super::super::panels_localization::format_with_heading(
            "p0719",
            &[("value0", &consent.retention)],
            "consent.retention_heading",
        ),
        panel_format(
            "p0720",
            &[("value0", &manager_event_timestamp(consent.captured_unix_ms))],
        ),
        panel_format(
            "p0721",
            &[
                ("value0", &format!("{}", consent.bytes)),
                ("value1", &format!("{}", consent.lines)),
                (
                    "value2",
                    if consent.truncated {
                        panel_text("p0722")
                    } else {
                        ""
                    },
                ),
            ],
        ),
        panel_format(
            "p0723",
            &[
                ("value0", &format!("{}", consent.risks.url_lines)),
                ("value1", &format!("{}", consent.risks.home_path_lines)),
                (
                    "value2",
                    &format!("{}", consent.risks.credential_word_lines),
                ),
                ("value3", &format!("{}", consent.risks.email_lines)),
                ("value4", &format!("{}", consent.risks.control_bytes)),
            ],
        ),
        panel_format(
            "p0724",
            &[
                ("value0", consent.backend.label()),
                ("value1", consent.model.label()),
                ("value2", &format!("{}", consent.turn_epoch)),
            ],
        ),
    ] {
        details.push(fit_text_prefix(
            font,
            &detail,
            text_width_limit,
            detail_size,
        ));
    }
    for (row, detail) in details.iter().enumerate() {
        draw_text(
            canvas,
            font,
            left,
            card.y + 96 + i32::try_from(row).unwrap_or(0) * 18,
            detail,
            detail_size,
            detail_color,
        );
    }
    draw_text(
        canvas,
        font,
        left,
        card.y + 304,
        panel_text("p0725"),
        theme.text(typography.overlays.consent_label),
        theme.color(palette.overlays.consent_label),
    );
    let digest_boundary = consent.digest.len().min(32);
    draw_text(
        canvas,
        font,
        left,
        card.y + 322,
        &consent.digest[..digest_boundary],
        digest_size,
        digest_color,
    );
    draw_text(
        canvas,
        font,
        left,
        card.y + 338,
        &consent.digest[digest_boundary..],
        digest_size,
        digest_color,
    );
    draw_text(
        canvas,
        font,
        left,
        layout.review.y - 12,
        if !presented {
            panel_text("p0709")
        } else if consent.requester_paused {
            panel_text("p0726")
        } else {
            panel_text("p0727")
        },
        theme.text(typography.overlays.consent_hint),
        theme.color(palette.overlays.consent_hint),
    );
    for (area, label, color) in [
        (
            layout.review,
            panel_text("p0728"),
            theme.color(palette.overlays.diagnostic_review),
        ),
        (
            layout.share,
            if presented {
                panel_text("p0729")
            } else {
                panel_text("p0297")
            },
            theme.color(if presented {
                palette.overlays.diagnostic_share
            } else {
                palette.overlays.consent_preparing
            }),
        ),
        (
            layout.deny,
            panel_text("p0711"),
            theme.color(palette.overlays.consent_deny),
        ),
    ] {
        draw_skinned_button(
            canvas,
            font,
            area,
            &looks::overlays::consent_button(color),
            State::REST,
            area.y + 25,
            label,
            button_size,
            button_label_color,
        );
    }
}

/// What the Prepare-chat card adds when the chats it would prepare start on
/// the work of the chat asking: where they start, and that merging one lands
/// that chat's work it carries too.
pub(crate) fn prepared_chat_consent_children_clause(chats: usize, commit: &str) -> String {
    crate::ui::view::panels_localization::plural(
        "permissions.children",
        chats as u64,
        &[("commit", crate::short_oid(commit))],
    )
}

pub(crate) fn prepared_chat_consent_body(
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    consent: &PreparedChatConsentWire,
    presented: bool,
    scroll: i32,
) -> ApprovalBody {
    use seeddesk_ui::appearance::metric;
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = theme.typography();
    let layout = prepared_chat_consent_layout(sidebar, width, height);
    let chats = consent.total_chats();
    let launches = consent.launch_count();
    let hint_size = theme.text(typography.overlays.consent_hint);
    let hint_color = theme.color(palette.overlays.consent_hint);
    let detail_size = theme.text(typography.overlays.consent_detail);
    let detail_color = theme.color(palette.overlays.consent_detail);
    let opening_size = theme.text(typography.overlays.prepare_chat_opening);
    let opening_color = theme.color(palette.overlays.prepare_chat_opening);
    let mut paragraphs = vec![
        (
            crate::ui::view::panels_localization::count("permissions.prepare_title", chats as u64),
            theme.text(typography.card.trusted_title),
            metric(28),
            theme.color(palette.overlays.prepare_chat_heading),
        ),
        (
            if chats == 1 {
                panel_text("p0735")
            } else if launches > 1 {
                panel_text("p0736")
            } else {
                panel_text("p0737")
            }
            .to_owned(),
            theme.text(typography.overlays.consent_subtitle),
            metric(18),
            theme.color(palette.overlays.prepare_chat_subtitle),
        ),
    ];
    let mut summary = if launches == 1 {
        panel_format(
            "p0738",
            &[
                ("value0", &consent.fleet.summary(consent.agent)),
                ("value1", &format!("{}", consent.opening_chars)),
                ("value2", &format!("{}", consent.opening_lines)),
            ],
        )
    } else {
        crate::ui::view::panels_localization::plural(
            "permissions.prepare_summary",
            chats as u64,
            &[
                ("launches", &launches.to_string()),
                ("chats", &chats.to_string()),
                ("characters", &consent.total_opening_chars().to_string()),
                ("lines", &consent.total_opening_lines().to_string()),
            ],
        )
    };
    if let Some(branch) = &consent.branch_from {
        summary.push_str(&prepared_chat_consent_children_clause(
            chats,
            &branch.commit,
        ));
    }
    paragraphs.push((
        summary,
        theme.text(typography.overlays.prepare_chat_targets),
        metric(17),
        detail_color,
    ));
    paragraphs.push((
        if consent.requester_paused {
            panel_text("p0742").to_owned()
        } else {
            panel_format(
                "p0743",
                &[("value0", &manager_event_timestamp(consent.expires_unix_ms))],
            )
        },
        hint_size,
        metric(17),
        if consent.requester_paused {
            theme.color(palette.sidebar.pending_confirmation)
        } else {
            hint_color
        },
    ));
    for (index, launch) in consent.launches().iter().enumerate() {
        paragraphs.push((
            super::super::panels_localization::format_with_heading(
                "p0744",
                &[
                    ("value0", &format!("{}", index + 1)),
                    ("value1", &launch.fleet.summary(launch.agent)),
                ],
                "consent.opening_heading",
            ),
            detail_size,
            metric(18),
            detail_color,
        ));
        paragraphs.push((
            launch.opening_preview.clone(),
            opening_size,
            metric(18),
            opening_color,
        ));
        if launch.opening_beyond_preview > 0 {
            paragraphs.push((
                crate::ui::view::panels_localization::plural(
                    "permissions.opening_preview",
                    launch.fleet.total() as u64,
                    &[("characters", &launch.opening_chars.to_string())],
                ),
                hint_size,
                metric(17),
                hint_color,
            ));
        }
    }
    paragraphs.push((
        if presented {
            if chats == 1 {
                panel_text("p0748")
            } else if launches > 1 {
                panel_text("p0749")
            } else {
                panel_text("p0750")
            }
        } else {
            panel_text("p0709")
        }
        .to_owned(),
        hint_size,
        metric(17),
        hint_color,
    ));
    ApprovalBody::new(
        font,
        ApprovalBody::viewport(layout.card, layout.create),
        paragraphs,
        scroll,
    )
}

/// Draw the card asking whether one chat's agent may prepare a bounded
/// proposal of one or more openings.
///
/// Every model/count pair and every opening are the whole question, so all are
/// represented on the card: the openings are read here, in the window that
/// will create the chats, rather than taken on the word of the conversation
/// underneath.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_prepared_chat_consent(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    consent: &PreparedChatConsentWire,
    presentation: PreparedChatConsentPresentation,
    scroll: i32,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let button_size = theme.text(theme.typography().overlays.consent_button_label);
    let button_label_color = theme.color(palette.overlays.consent_button_label);
    let presented = matches!(presentation, PreparedChatConsentPresentation::Presented);
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        sidebar,
        0,
        pixel_width.saturating_sub(sidebar),
        pixel_height,
        theme.veil(palette.card.modal_veil),
    );
    let layout = prepared_chat_consent_layout(sidebar, width, height);
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::overlays::prepare_chat_card());
    let chats = consent.total_chats();
    prepared_chat_consent_body(font, sidebar, width, height, consent, presented, scroll)
        .render(canvas, font);
    for (area, label, color) in [
        (
            layout.create,
            if presented {
                crate::ui::view::panels_localization::count(
                    "permissions.prepare_button",
                    chats as u64,
                )
            } else {
                panel_text("p0297").to_owned()
            },
            theme.color(if presented {
                palette.overlays.prepare_chat_confirm
            } else {
                palette.overlays.consent_preparing
            }),
        ),
        (
            layout.cancel,
            panel_text("p0513").to_owned(),
            theme.color(palette.overlays.consent_deny),
        ),
    ] {
        draw_skinned_button(
            canvas,
            font,
            area,
            &looks::overlays::consent_button(color),
            State::REST,
            area.y + 25,
            &label,
            button_size,
            button_label_color,
        );
    }
}
