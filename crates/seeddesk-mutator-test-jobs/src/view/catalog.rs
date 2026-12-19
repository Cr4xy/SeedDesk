//! Overview's Files and Definitions pages: Files ranks tracked files by triggered job count and
//! unfolds direct plus transitive jobs linking to Definitions;
//! Definitions groups declared job cards by kind with file counts, groups, and dependency links.

use super::*;
use crate::panels_localization::{format as panel_format, text as panel_text};
use crate::test_jobs::catalog::{Catalog, CatalogFile, CatalogJob, FileJobs};
use crate::themed_text;

mod descriptions;

#[cfg(test)]
pub(super) mod tests;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FileOrder {
    #[default]
    Jobs,
    Path,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobChip {
    pub job: usize,
    pub id: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileLine {
    pub file: usize,
    /// Its place when the files stand most jobs first, first being 1.
    pub rank: usize,
    pub path: String,
    pub count: Option<usize>,
    pub configuration: bool,
    pub hub: bool,
    pub test: bool,
    pub unfolded: bool,
    /// Its count against every declared job, for the bar beside it.
    pub share: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DefinitionLine {
    pub job: usize,
    pub id: String,
    pub kind: String,
    pub named_by: usize,
    pub started_by: usize,
}

/// Cached wrapped job descriptions keyed by (width, text_size, catalog, language)
/// so character measurement is not repeated on every frame and press.
#[derive(Default)]
pub struct WrappedDescriptions {
    key: Option<(i32, u32, usize, seeddesk_locale::Language)>,
    lines: Vec<Vec<String>>,
}

/// The kinds in the order the Definitions page shows them; any other kind
/// follows by name.
const KIND_ORDER: [&str; 5] = ["build", "format", "check", "tests", "vm"];

fn kind_rank(kind: &str) -> (usize, &str) {
    (
        KIND_ORDER
            .iter()
            .position(|each| *each == kind)
            .unwrap_or(KIND_ORDER.len()),
        kind,
    )
}

fn kind_section(kind: &str) -> (String, &'static str) {
    match kind {
        "build" => (panel_text("p0453").to_owned(), panel_text("p0454")),
        "format" => (panel_text("p0455").to_owned(), panel_text("p0456")),
        "check" => (panel_text("p0457").to_owned(), panel_text("p0458")),
        "tests" => (panel_text("p0459").to_owned(), panel_text("p0460")),
        "vm" => ("VM".to_owned(), panel_text("p0462")),
        other => (other.to_owned(), ""),
    }
}

fn plural(count: usize, key: &str) -> String {
    crate::panels_localization::count(key, count as u64)
}

/// `names` joined as a person lists them: "a", "a and b", "a, b and c".
fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => panel_format("p0463", &[("value0", &rest.join(", ")), ("last", last)]),
    }
}

fn description_size() -> f32 {
    themed_text(|typography| typography.test_jobs.description)
}

pub(super) fn wrapped(
    font: &Font,
    width: i32,
    text: &str,
    line: impl Fn(String) -> TestJobsLine,
) -> Vec<TestJobsLine> {
    wrap_text(
        font,
        text,
        (width - 2 * content_inset()).max(1),
        description_size(),
    )
    .into_iter()
    .map(line)
    .collect()
}

fn chip_rows(catalog: &Catalog, jobs: &[usize], width: i32) -> Vec<TestJobsLine> {
    let mut chips: Vec<JobChip> = jobs
        .iter()
        .filter_map(|job| catalog.jobs.get(*job).map(|entry| (*job, entry)))
        .map(|(job, entry)| JobChip {
            job,
            id: entry.id.clone(),
            kind: entry.kind.clone(),
        })
        .collect();
    chips.sort_by(|left, right| {
        kind_rank(&left.kind)
            .cmp(&kind_rank(&right.kind))
            .then_with(|| left.id.cmp(&right.id))
    });
    let columns = cell_columns(width);
    let mut chips = chips.into_iter().peekable();
    let mut rows = Vec::new();
    while chips.peek().is_some() {
        rows.push(TestJobsLine::Chips(chips.by_ref().take(columns).collect()));
    }
    rows
}

pub(super) fn chip_areas(area: &Area, count: usize) -> Vec<Area> {
    let inset = content_inset();
    let columns = cell_columns(area.width);
    let pitch = (area.width - 2 * inset) / i32::try_from(columns).unwrap_or(1).max(1);
    let height = metric(24);
    (0..count)
        .map(|index| Area {
            x: area.x + inset + i32::try_from(index).unwrap_or(0) * pitch,
            y: area.y + (area.height - height) / 2,
            width: pitch - metric(6),
            height,
        })
        .collect()
}

fn catalog_or_note<'a>(
    panel: &'a TestJobsPanel,
    reading: &str,
) -> Result<&'a Catalog, Vec<TestJobsLine>> {
    match &panel.catalog {
        None => Err(vec![TestJobsLine::Note(reading.to_owned())]),
        Some(Err(error)) => Err(vec![TestJobsLine::Note(panel_format(
            "p0464",
            &[("error", error)],
        ))]),
        Some(Ok(catalog)) => Ok(catalog),
    }
}

pub(super) fn files_lines(panel: &TestJobsPanel, font: &Font, width: i32) -> Vec<TestJobsLine> {
    let catalog = match catalog_or_note(panel, panel_text("p0465")) {
        Ok(catalog) => catalog,
        Err(lines) => return lines,
    };
    let mut lines = wrapped(
        font,
        width,
        &panel_format(
            "p0466",
            &[("value0", &plural(catalog.files.len(), "count.files"))],
        ),
        TestJobsLine::Prose,
    );
    lines.push(TestJobsLine::Gap);
    let ranked = catalog.ranked();
    let mut rank = vec![0; catalog.files.len()];
    for (place, file) in ranked.iter().enumerate() {
        rank[*file] = place + 1;
    }
    let order: Vec<usize> = match panel.file_order {
        FileOrder::Jobs => ranked.to_vec(),
        FileOrder::Path => (0..catalog.files.len()).collect(),
    };
    let total = catalog.jobs.len().max(1) as f32;
    for file in order {
        let entry = &catalog.files[file];
        let unfolded = panel.unfolded.contains(&file);
        let (hub, test) = match &entry.jobs {
            FileJobs::Mapped { hub, test, .. } => (*hub, *test),
            FileJobs::Configuration | FileJobs::Unmapped(_) => (false, false),
        };
        let count = entry.count();
        lines.push(TestJobsLine::File(FileLine {
            file,
            rank: rank[file],
            path: entry.path.clone(),
            count,
            configuration: matches!(entry.jobs, FileJobs::Configuration),
            hub,
            test,
            unfolded,
            share: count.map_or(0.0, |count| count as f32 / total),
        }));
        if unfolded {
            lines.extend(file_detail(catalog, entry, font, width));
            lines.push(TestJobsLine::Pad);
            lines.push(TestJobsLine::Gap);
        }
    }
    lines
}

fn file_detail(
    catalog: &Catalog,
    file: &CatalogFile,
    font: &Font,
    width: i32,
) -> Vec<TestJobsLine> {
    let mut lines = Vec::new();
    let status = |text: &str| wrapped(font, width, text, TestJobsLine::Status);
    match &file.jobs {
        FileJobs::Configuration => lines.extend(status(panel_text("p0469"))),
        FileJobs::Unmapped(reason) => {
            lines.extend(status(&panel_format("p0470", &[("reason", reason)])))
        }
        FileJobs::Mapped {
            named,
            needed,
            groups,
            ignored,
            test,
            ..
        } => {
            let total = named.len() + needed.len();
            if total == 0 {
                lines.extend(status(panel_text("p0471")));
            } else {
                let mut sentence = panel_format(
                    "p0472",
                    &[
                        ("value0", &plural(total, "count.jobs")),
                        ("value1", &format!("{}", named.len())),
                    ],
                );
                if !groups.is_empty() {
                    let groups: Vec<String> =
                        groups.iter().map(|group| format!("@{group}")).collect();
                    sentence.push_str(&panel_format("p0476", &[("value0", &listed(&groups))]));
                }
                if !needed.is_empty() {
                    sentence.push_str(&panel_format(
                        "p0477",
                        &[("value0", &format!("{}", needed.len()))],
                    ));
                }
                sentence.push('.');
                lines.extend(status(&sentence));
            }
            if *test {
                lines.extend(status(panel_text("p0478")));
            }
            if !ignored.is_empty() {
                lines.extend(status(&panel_format(
                    "p0479",
                    &[("value0", &listed(ignored))],
                )));
            }
            if !named.is_empty() {
                lines.push(TestJobsLine::Heading(panel_format(
                    "p0480",
                    &[("value0", &format!("{}", named.len()))],
                )));
                lines.extend(chip_rows(catalog, named, width));
            }
            if !needed.is_empty() {
                lines.push(TestJobsLine::Heading(panel_format(
                    "p0481",
                    &[("value0", &format!("{}", needed.len()))],
                )));
                lines.extend(chip_rows(catalog, needed, width));
            }
        }
    }
    lines
}

pub(super) fn definitions_lines(
    panel: &TestJobsPanel,
    font: &Font,
    width: i32,
) -> Vec<TestJobsLine> {
    let catalog = match catalog_or_note(panel, panel_text("p0482")) {
        Ok(catalog) => catalog,
        Err(lines) => return lines,
    };
    let from_apps = catalog
        .jobs
        .iter()
        .filter(|job| job.declared_in.is_some())
        .count();
    let mut lines = wrapped(
        font,
        width,
        &panel_format(
            "p0483",
            &[
                ("value0", &plural(catalog.jobs.len(), "count.jobs")),
                ("value1", &format!("{}", catalog.jobs.len() - from_apps)),
                ("value2", &format!("{}", from_apps)),
            ],
        ),
        TestJobsLine::Prose,
    );
    let mut kinds: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, job) in catalog.jobs.iter().enumerate() {
        match kinds.iter_mut().find(|(kind, _)| *kind == job.kind) {
            Some((_, jobs)) => jobs.push(index),
            None => kinds.push((job.kind.clone(), vec![index])),
        }
    }
    kinds.sort_by(|left, right| kind_rank(&left.0).cmp(&kind_rank(&right.0)));
    lines.push(TestJobsLine::Kinds(
        kinds
            .iter()
            .map(|(kind, jobs)| (kind.clone(), jobs.len()))
            .collect(),
    ));
    lines.push(TestJobsLine::Gap);

    let width_inside = (width - 2 * content_inset()).max(1);
    let size = description_size();
    let mut cache = panel
        .descriptions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (
        width_inside,
        size.to_bits(),
        catalog.jobs.len(),
        seeddesk_locale::presentation::preferences().language,
    );
    if cache.key != Some(key) {
        cache.lines = catalog
            .jobs
            .iter()
            .map(|job| {
                let description = descriptions::display(job);
                if description.trim().is_empty() {
                    Vec::new()
                } else {
                    wrap_text(font, description, width_inside, size)
                }
            })
            .collect();
        cache.key = Some(key);
    }

    for (kind, mut jobs) in kinds {
        let (title, about) = kind_section(&kind);
        lines.push(TestJobsLine::Section {
            kind,
            title,
            count: jobs.len(),
            about: about.to_owned(),
        });
        jobs.sort_by_key(|job| catalog.jobs[*job].id.as_str());
        for index in jobs {
            let job = &catalog.jobs[index];
            lines.push(TestJobsLine::DefinitionTitle(DefinitionLine {
                job: index,
                id: job.id.clone(),
                kind: job.kind.clone(),
                named_by: job.named_by,
                started_by: job.started_by,
            }));
            lines.extend(
                cache.lines[index]
                    .iter()
                    .cloned()
                    .map(TestJobsLine::Description),
            );
            let tags = job_tags(job);
            if !tags.is_empty() {
                lines.push(TestJobsLine::Tags(tags));
            }
            if !job.needs.is_empty() {
                lines.push(TestJobsLine::Heading(panel_format(
                    "p0484",
                    &[("value0", &format!("{}", job.needs.len()))],
                )));
                lines.extend(chip_rows(catalog, &job.needs, width));
            }
            if !job.needed_by.is_empty() {
                lines.push(TestJobsLine::Heading(panel_format(
                    "p0485",
                    &[("value0", &format!("{}", job.needed_by.len()))],
                )));
                lines.extend(chip_rows(catalog, &job.needed_by, width));
            }
            lines.push(TestJobsLine::Pad);
            lines.push(TestJobsLine::Gap);
        }
    }
    lines
}

fn job_tags(job: &CatalogJob) -> Vec<String> {
    let mut tags = Vec::new();
    if job.skip_hashing {
        tags.push(panel_text("p0486").to_owned());
    }
    if let Some(path) = &job.declared_in {
        tags.push(panel_format(
            "p0487",
            &[(
                "value0",
                path.strip_suffix("/TestJobDefinitions.json")
                    .unwrap_or(path),
            )],
        ));
    }
    let mut groups: Vec<String> = job.groups.iter().map(|group| format!("@{group}")).collect();
    groups.sort();
    tags.extend(groups);
    tags
}

pub fn definition_line(
    panel: &TestJobsPanel,
    font: &Font,
    width: i32,
    job: usize,
) -> Option<usize> {
    definitions_lines(panel, font, width)
        .iter()
        .position(|line| matches!(line, TestJobsLine::DefinitionTitle(title) if title.job == job))
}

pub(super) fn line_buttons(
    line: &TestJobsLine,
    area: &Area,
) -> Vec<(TestJobsAction, Area, String)> {
    match line {
        TestJobsLine::File(file) => {
            vec![(TestJobsAction::File(file.file), *area, file.path.clone())]
        }
        TestJobsLine::Chips(chips) => chips
            .iter()
            .zip(chip_areas(area, chips.len()))
            .map(|(chip, chip_area)| {
                (
                    TestJobsAction::Definition(chip.job),
                    chip_area,
                    chip.id.clone(),
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn pill(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    middle: i32,
    label: &str,
    fill: Color,
    color: Color,
) -> i32 {
    let size = themed_text(|typography| typography.test_jobs.tag);
    let width = text_width(font, label, size).ceil() as i32 + metric(14);
    let height = metric(18);
    rounded_rect(
        canvas,
        x,
        middle - height / 2,
        width,
        height,
        height / 2,
        fill,
    );
    draw_centered_text(
        canvas,
        font,
        x + width / 2,
        middle + metric(4),
        label,
        size,
        color,
    );
    width
}

pub(super) fn render_file(
    canvas: &mut Canvas<'_>,
    font: &Font,
    columns: &[(i32, i32)],
    area: &Area,
    line: &FileLine,
) {
    let size = test_jobs_text_size();
    let text = baseline(area);
    let middle = area.y + area.height / 2;
    let inset = content_inset();
    let edge = area.x + area.width;
    if let Some(&(_, right)) = columns.first() {
        draw_text_right_aligned(
            canvas,
            font,
            right - inset,
            text,
            &line.rank.to_string(),
            small_text_size(),
            muted_color(),
        );
    }
    if let Some(&(left, right)) = columns.get(1) {
        draw_chevron(
            canvas,
            left + inset,
            middle,
            line.unfolded,
            muted_color(),
            i32::MIN,
            i32::MAX,
        );
        let mut x = left + inset + metric(16);
        let mut badges_left = right - inset;
        let mut badges = Vec::new();
        if line.test {
            badges.push((
                "test",
                mix_color(surface_color(), kind_color("tests"), 0.3),
                mix_color(kind_color("tests"), text_color(), 0.4),
            ));
        }
        if line.hub {
            badges.push((
                "hub",
                mix_color(surface_color(), overrun_color(), 0.3),
                mix_color(overrun_color(), text_color(), 0.4),
            ));
        }
        for (label, fill, color) in &badges {
            let width = text_width(
                font,
                label,
                themed_text(|typography| typography.test_jobs.tag),
            )
            .ceil() as i32
                + metric(14);
            badges_left -= width;
            pill(canvas, font, badges_left, middle, label, *fill, *color);
            badges_left -= metric(6);
        }
        let room = (badges_left - metric(8) - x).max(1);
        let (directory, name) = match line.path.rsplit_once('/') {
            Some((directory, name)) => (format!("{directory}/"), name.to_owned()),
            None => (String::new(), line.path.clone()),
        };
        let name_width = text_width(font, &name, size).ceil() as i32;
        if name_width >= room || directory.is_empty() {
            draw_text(
                canvas,
                font,
                x,
                text,
                &fit_text_prefix(font, &name, room, size),
                size,
                text_color(),
            );
        } else {
            // The directory gives way to the name, shortened from its start
            // so the part nearest the name stays.
            let directory_room = room - name_width;
            let shown = fit_directory(font, &directory, directory_room, size);
            draw_text(canvas, font, x, text, &shown, size, muted_color());
            x += text_width(font, &shown, size).ceil() as i32;
            draw_text(canvas, font, x, text, &name, size, text_color());
        }
    }
    if let Some(&(left, right)) = columns.get(2) {
        if left >= edge {
            return;
        }
        let room = (right - left - 2 * inset).max(1);
        match line.count {
            Some(count) => {
                let figure = count.to_string();
                let figure_width = metric(44);
                draw_text_right_aligned(
                    canvas,
                    font,
                    left + inset + figure_width,
                    text,
                    &figure,
                    size,
                    text_color(),
                );
                let bar_left = left + inset + figure_width + metric(12);
                meter(
                    canvas,
                    bar_left,
                    middle - metric(3),
                    (right - inset - bar_left).max(1),
                    metric(6),
                    line.share,
                    link_color(),
                );
            }
            None => {
                let (words, color) = if line.configuration {
                    (panel_text("p0321"), muted_color())
                } else {
                    (panel_text("p0322"), failed_color())
                };
                draw_text(
                    canvas,
                    font,
                    left + inset,
                    text,
                    &fit_text_prefix(font, words, room, size),
                    size,
                    color,
                );
            }
        }
    }
}

fn fit_directory(font: &Font, directory: &str, room: i32, size: f32) -> String {
    let room = room as f32;
    if text_width(font, directory, size) <= room {
        return directory.to_owned();
    }
    let characters: Vec<char> = directory.chars().collect();
    (1..=characters.len())
        .map(|start| {
            std::iter::once('…')
                .chain(characters[start..].iter().copied())
                .collect::<String>()
        })
        .find(|shown| text_width(font, shown, size) <= room)
        .unwrap_or_default()
}

pub(super) fn render_heading(canvas: &mut Canvas<'_>, font: &Font, area: &Area, text: &str) {
    draw_text(
        canvas,
        font,
        area.x + content_inset(),
        area.y + area.height - metric(8),
        &fit_text_prefix(
            font,
            text,
            (area.width - 2 * content_inset()).max(1),
            small_text_size(),
        ),
        small_text_size(),
        link_color(),
    );
}

pub(super) fn render_chips(canvas: &mut Canvas<'_>, font: &Font, area: &Area, chips: &[JobChip]) {
    let size = themed_text(|typography| typography.test_jobs.chip);
    for (chip, place) in chips.iter().zip(chip_areas(area, chips.len())) {
        let middle = place.y + place.height / 2;
        skins::on(canvas).button(place, &looks::test_jobs::chip(), State::REST);
        let mark_x = place.x + metric(12);
        dot(
            canvas,
            mark_x,
            middle,
            metric(4) as f32,
            kind_color(&chip.kind),
        );
        let name_left = mark_x + metric(10);
        draw_chevron(
            canvas,
            place.x + place.width - metric(16),
            middle,
            false,
            link_color(),
            i32::MIN,
            i32::MAX,
        );
        draw_text(
            canvas,
            font,
            name_left,
            middle + metric(5),
            &fit_text_prefix(
                font,
                &chip.id,
                (place.x + place.width - metric(22) - name_left).max(1),
                size,
            ),
            size,
            text_color(),
        );
    }
}

pub(super) fn render_kinds(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: &Area,
    kinds: &[(String, usize)],
) {
    let inset = content_inset();
    let total: usize = kinds.iter().map(|(_, count)| count).sum();
    if total == 0 {
        return;
    }
    let left = area.x + inset;
    let width = (area.width - 2 * inset).max(1);
    let bar_y = area.y + metric(10);
    let bar_height = metric(14);
    rounded_rect(
        canvas,
        left,
        bar_y,
        width,
        bar_height,
        bar_height / 2,
        track_color(),
    );
    let mut x = left;
    let mut seen = 0;
    for (index, (kind, count)) in kinds.iter().enumerate() {
        seen += count;
        let end = if index + 1 == kinds.len() {
            left + width
        } else {
            left + (width as f32 * seen as f32 / total as f32).round() as i32
        };
        if end > x {
            fill_rect(
                canvas,
                x,
                bar_y,
                (end - x - metric(2)).max(1),
                bar_height,
                kind_color(kind),
            );
        }
        x = end;
    }
    let size = small_text_size();
    let middle = bar_y + bar_height + metric(20);
    let mut x = left;
    for (kind, count) in kinds {
        dot(
            canvas,
            x + metric(5),
            middle,
            metric(5) as f32,
            kind_color(kind),
        );
        let label = format!("{count} {kind}");
        draw_text(
            canvas,
            font,
            x + metric(16),
            middle + metric(4),
            &label,
            size,
            text_color(),
        );
        x += metric(16) + text_width(font, &label, size).ceil() as i32 + metric(22);
        if x >= area.x + area.width {
            break;
        }
    }
}

pub(super) fn render_section(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: &Area,
    kind: &str,
    title: &str,
    count: usize,
    about: &str,
) {
    let inset = content_inset();
    let text = area.y + area.height - metric(12);
    let middle = text - metric(5);
    let tag = kind_tag(canvas, font, area.x + inset, middle, kind);
    let size = themed_text(|typography| typography.test_jobs.section);
    let heading = format!("{title}  ·  {}", plural(count, "count.jobs"));
    let x = area.x + inset + tag + metric(10);
    draw_text(canvas, font, x, text, &heading, size, text_color());
    let after = x + text_width(font, &heading, size).ceil() as i32 + metric(16);
    let room = area.x + area.width - inset - after;
    if !about.is_empty() && room > metric(60) {
        draw_text(
            canvas,
            font,
            after,
            text,
            &fit_text_prefix(font, about, room, small_text_size()),
            small_text_size(),
            muted_color(),
        );
    }
}

pub(super) fn render_definition_title(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: &Area,
    line: &DefinitionLine,
) {
    let inset = content_inset();
    let middle = area.y + area.height / 2;
    let text = middle + metric(5);
    let tag = kind_tag(canvas, font, area.x + inset, middle, &line.kind);
    let small = small_text_size();
    let summary = format!(
        "named by {}  ·  started by a change to any of {}",
        plural(line.named_by, "count.files"),
        plural(line.started_by, "count.files"),
    );
    let right = area.x + area.width - inset;
    draw_text_right_aligned(
        canvas,
        font,
        right,
        text - metric(1),
        &summary,
        small,
        muted_color(),
    );
    let left = area.x + inset + tag + metric(10);
    let room = (right - text_width(font, &summary, small).ceil() as i32 - metric(16) - left).max(1);
    draw_text(
        canvas,
        font,
        left,
        text,
        &fit_text_prefix(
            font,
            &line.id,
            room,
            themed_text(|typography| typography.test_jobs.definition_title),
        ),
        themed_text(|typography| typography.test_jobs.definition_title),
        text_color(),
    );
}

pub(super) fn render_tags(canvas: &mut Canvas<'_>, font: &Font, area: &Area, tags: &[String]) {
    let middle = area.y + area.height / 2;
    let mut x = area.x + content_inset();
    for tag in tags {
        let width = text_width(
            font,
            tag,
            themed_text(|typography| typography.test_jobs.tag),
        )
        .ceil() as i32
            + metric(14);
        if x + width > area.x + area.width - content_inset() {
            break;
        }
        let (fill, color) = if tag.starts_with('@') {
            (track_color(), muted_color())
        } else {
            (
                mix_color(surface_color(), link_color(), 0.25),
                mix_color(link_color(), text_color(), 0.4),
            )
        };
        x += pill(canvas, font, x, middle, tag, fill, color) + metric(6);
    }
}

pub(super) fn render_text(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: &Area,
    text: &str,
    color: Color,
) {
    draw_text(
        canvas,
        font,
        area.x + content_inset(),
        area.y + area.height - metric(6),
        text,
        description_size(),
        color,
    );
}
