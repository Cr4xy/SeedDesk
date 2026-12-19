//! Cross-attention DTW word alignment (matching OpenAI's Whisper): standardizes alignment-head
//! attention across tokens, smooths along time, and takes the monotonic minimum-cost path from
//! first token/moment to last.

pub const MOMENTS_PER_SECOND: f64 = 50.0;
const SMOOTHING: usize = 7;

/// One word as it was heard: its text and when it began and ended, in
/// seconds from the start of what was heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

/// `attention`'s rows, one for each token, its columns the moments, evened
/// out so that each moment's column has the same spread whatever the token,
/// then smoothed along the moments.
pub fn evened(attention: &[Vec<f32>]) -> Vec<Vec<f32>> {
    let rows = attention.len();
    let columns = attention.first().map_or(0, Vec::len);
    let mut out = vec![vec![0f32; columns]; rows];
    for column in 0..columns {
        let mean = attention.iter().map(|row| row[column]).sum::<f32>() / rows.max(1) as f32;
        let variance = attention
            .iter()
            .map(|row| (row[column] - mean).powi(2))
            .sum::<f32>()
            / rows.max(1) as f32;
        let spread = variance.sqrt().max(1e-10);
        for (row, held) in out.iter_mut().zip(attention) {
            row[column] = (held[column] - mean) / spread;
        }
    }
    out.iter().map(|row| smoothed(row)).collect()
}

/// The median of each moment and its neighbours, the ends held.
fn smoothed(row: &[f32]) -> Vec<f32> {
    let half = SMOOTHING / 2;
    (0..row.len())
        .map(|at| {
            let mut window: Vec<f32> = (0..SMOOTHING)
                .map(|step| {
                    let index = (at + step).saturating_sub(half).min(row.len() - 1);
                    row[index]
                })
                .collect();
            window.sort_by(f32::total_cmp);
            window[half]
        })
        .collect()
}

/// The moment each row of `map` begins at, by the cheapest way through
/// `-map` from its first row and moment to its last, which moves only on to
/// the next row, the next moment, or both.
pub fn path(map: &[Vec<f32>]) -> Vec<usize> {
    let rows = map.len();
    let columns = map.first().map_or(0, Vec::len);
    if rows == 0 || columns == 0 {
        return Vec::new();
    }
    let mut cost = vec![vec![f32::INFINITY; columns + 1]; rows + 1];
    // 0: from both before, 1: from the row before, 2: from the moment before.
    let mut came = vec![vec![0u8; columns + 1]; rows + 1];
    cost[0][0] = 0.0;
    for column in 1..=columns {
        for row in 1..=rows {
            let options = [
                cost[row - 1][column - 1],
                cost[row - 1][column],
                cost[row][column - 1],
            ];
            let (way, least) = options
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.total_cmp(b.1))
                .map(|(way, least)| (way as u8, *least))
                .unwrap_or((0, f32::INFINITY));
            cost[row][column] = least - map[row - 1][column - 1];
            came[row][column] = way;
        }
    }
    let mut steps = Vec::new();
    let (mut row, mut column) = (rows, columns);
    while row > 0 || column > 0 {
        steps.push((row.saturating_sub(1), column.saturating_sub(1)));
        let way = if row == 0 {
            2
        } else if column == 0 {
            1
        } else {
            came[row][column]
        };
        match way {
            0 => {
                row -= 1;
                column -= 1;
            }
            1 => row -= 1,
            _ => column -= 1,
        }
    }
    steps.reverse();
    let mut begins = vec![0; rows];
    let mut seen = vec![false; rows];
    for (row, column) in steps {
        if !seen[row] {
            seen[row] = true;
            begins[row] = column;
        }
    }
    begins
}

/// Builds `Word`s from token byte `pieces` with start moments `begins`, final `end`, and time
/// `offset`. Space-prefixed tokens start a new word; punctuation-only tokens attach to the
/// preceding word.
pub fn words(pieces: &[Vec<u8>], begins: &[usize], end: usize, offset: f64) -> Vec<Word> {
    let seconds = |moment: usize| offset + moment as f64 / MOMENTS_PER_SECOND;
    let mut out: Vec<(Vec<u8>, usize, usize)> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        let begin = begins.get(index).copied().unwrap_or(end);
        let starts_word = piece.first() == Some(&b' ');
        let punctuation = piece
            .iter()
            .all(|byte| byte.is_ascii_punctuation() || *byte == b' ');
        match out.last_mut() {
            Some(word) if !starts_word || (punctuation && !piece.is_empty()) => {
                word.0.extend_from_slice(piece);
            }
            _ => out.push((piece.clone(), begin, end)),
        }
    }
    let count = out.len();
    let starts: Vec<usize> = out.iter().map(|word| word.1).collect();
    out.into_iter()
        .enumerate()
        .filter_map(|(index, (bytes, begin, _))| {
            let finish = if index + 1 < count {
                starts[index + 1]
            } else {
                end
            };
            let text = String::from_utf8_lossy(&bytes).trim().to_owned();
            (!text.is_empty()).then(|| Word {
                text,
                start: seconds(begin),
                end: seconds(finish.max(begin)),
            })
        })
        .collect()
}

/// Trims pauses (>=0.12 s; shorter is intra-speech breath) from `words` against 16 kHz mono
/// `samples` at `offset`: quiet threshold is 20 ms (1/50 s) level 10 dB above floor, clamped to
/// [-40 dB, -20 dB] of peak (keeps faint tails, rejects hum/murmur). Caps each word at 0.4 s + 0.08
/// s/letter to drop trailing coughs/grunts.
pub fn fitted(words: &mut [Word], samples: &[f32], offset: f64) {
    const STEP: usize = crate::audio::RATE / 50;
    let levels: Vec<f32> = samples
        .chunks(STEP)
        .map(|chunk| (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt())
        .collect();
    let loudest = levels.iter().copied().fold(0f32, f32::max);
    let mut sorted = levels.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted.get(sorted.len() / 5).copied().unwrap_or(0.0);
    let line = (floor * 3.16).clamp(loudest * 0.01, loudest * 0.1);
    let quiet = |seconds: f64| {
        let at = ((seconds - offset) * 50.0).floor();
        at < 0.0 || levels.get(at as usize).is_none_or(|level| *level < line)
    };
    // A word keeps its own length at least; quiet shorter than a pause is
    // a breath inside speech, and stays with the word.
    let (least, pause) = (0.06, 0.12);
    for word in words {
        let mut start = word.start;
        while word.end - start > least && quiet(start + 0.01) {
            start += 0.02;
        }
        if start - word.start >= pause {
            word.start = start;
        }
        let letters = word.text.chars().filter(|c| c.is_alphanumeric()).count();
        let heard_to = word.end;
        word.end = word.end.min(word.start + 0.4 + 0.08 * letters as f64);
        let mut end = word.end;
        while end - word.start > least && quiet(end - 0.01) {
            end -= 0.02;
        }
        if heard_to - end >= pause {
            word.end = end;
        }
        word.start = (word.start * 1000.0).round() / 1000.0;
        word.end = (word.end * 1000.0).round() / 1000.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_through_a_clear_map_follows_its_bright_band() {
        let mut map = vec![vec![0f32; 8]; 3];
        for (row, span) in [(0, 0..2), (1, 2..6), (2, 6..8)] {
            for column in span {
                map[row][column] = 1.0;
            }
        }
        assert_eq!(path(&map), [0, 2, 6]);
    }

    #[test]
    fn evening_out_keeps_the_brightest_token_of_each_moment_brightest() {
        let attention = vec![vec![0.9, 0.1, 0.1, 0.1], vec![0.1, 0.8, 0.9, 0.7]];
        let even = evened(&attention);
        assert!(even[0][0] > even[1][0]);
        assert!(even[1][2] > even[0][2]);
    }

    #[test]
    fn a_word_is_held_to_its_own_sound_and_not_the_quiet_around_it() {
        let samples: Vec<f32> = (0..32_000)
            .map(|at| {
                let seconds = at as f32 / 16_000.0;
                if (0.5..1.0).contains(&seconds) {
                    (seconds * 1_300.0).sin() * 0.5
                } else {
                    0.0001
                }
            })
            .collect();
        let mut words = vec![Word {
            text: "hi".into(),
            start: 10.3,
            end: 11.6,
        }];
        fitted(&mut words, &samples, 10.0);
        assert!((words[0].start - 10.5).abs() <= 0.021, "{words:?}");
        assert!((words[0].end - 11.0).abs() <= 0.021, "{words:?}");
    }

    #[test]
    fn pieces_make_words_with_their_punctuation_and_times() {
        let pieces: Vec<Vec<u8>> = [" Guten", " Mor", "gen", ",", " world", "."]
            .iter()
            .map(|piece| piece.as_bytes().to_vec())
            .collect();
        let found = words(&pieces, &[0, 25, 40, 50, 60, 90], 100, 2.0);
        let said: Vec<(&str, f64, f64)> = found
            .iter()
            .map(|word| (word.text.as_str(), word.start, word.end))
            .collect();
        assert_eq!(
            said,
            [
                ("Guten", 2.0, 2.5),
                ("Morgen,", 2.5, 3.2),
                ("world.", 3.2, 4.0)
            ]
        );
    }

    fn sound(spans: &[(f32, f32, f32)], seconds: f32) -> Vec<f32> {
        (0..(seconds * 16_000.0) as usize)
            .map(|at| {
                let time = at as f32 / 16_000.0;
                let level = spans
                    .iter()
                    .find(|(from, to, _)| (*from..*to).contains(&time))
                    .map_or(0.000_05, |span| span.2);
                (time * 1_300.0).sin() * level
            })
            .collect()
    }

    #[test]
    fn a_quiet_word_beside_a_loud_one_is_still_speech() {
        // A loud word, then a word 25 dB quieter, then silence.
        let samples = sound(&[(0.2, 0.7, 0.5), (0.7, 1.3, 0.028)], 2.0);
        let mut words = vec![
            Word {
                text: "Laut".into(),
                start: 0.2,
                end: 0.7,
            },
            Word {
                text: "leise".into(),
                start: 0.7,
                end: 1.5,
            },
        ];
        fitted(&mut words, &samples, 0.0);
        assert_eq!(
            (words[1].start, words[1].end > 1.25),
            (0.7, true),
            "{words:?}"
        );
        assert!(words[1].end <= 1.33, "{words:?}");
    }

    #[test]
    fn a_word_stretched_over_sounds_that_are_no_words_ends_where_it_would() {
        let samples = sound(&[(1.0, 1.3, 0.3), (1.4, 5.4, 0.3)], 6.0);
        let mut words = vec![Word {
            text: "und".into(),
            start: 1.0,
            end: 5.4,
        }];
        fitted(&mut words, &samples, 0.0);
        assert_eq!(words[0].start, 1.0);
        assert!((words[0].end - 1.64).abs() < 0.001, "{words:?}");
    }
}
