//! Adaptive Dormand–Prince RK45 ODE solver for CPU answers/curves. The GPU card uses fixed-step
//! classical RK4 ([`CARD_STEP`]) so pixels split into uniform time bands, agreeing except on
//! chaotic flows.

/// How closely each step must follow the flow: its error, measured against
/// the size of what it moves, must stay below this.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Accuracy(f64);

impl Accuracy {
    /// For a number worked out once and shown to twelve digits.
    pub const ANSWER: Self = Self(1e-13);
    /// For a picture: closer than a pixel can show, at a fraction of the
    /// steps.
    pub const PICTURE: Self = Self(1e-8);
}

/// Step cap (accepted + rejected) per flow before giving up (`Stopped::Stuck`); ample for long
/// oscillations while bounding worker CPU time.
pub const MOST_STEPS: u64 = 400_000;

/// How long one of the card's steps is, at most, in units of the flow's own
/// time. A power of two, so every step lands where the processor's would.
pub const CARD_STEP: f64 = 1.0 / 128.0;

pub fn card_steps(span: f64) -> u64 {
    if !span.is_finite() {
        return 0;
    }
    // Whole, not negative, and bounded by the check above.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let steps = (span.abs() / CARD_STEP).ceil().min(MOST_STEPS as f64) as u64;
    steps
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// A value ran off the end of the numbers, or had none.
    Broke,
    /// Steps had to be so short that time no longer moved, or there were
    /// more of them than [`MOST_STEPS`].
    Stuck,
}

/// The Dormand–Prince tableau: where in a step each stage is taken, and how
/// much of every stage before it goes into it.
const C: [f64; 7] = [0.0, 1.0 / 5.0, 3.0 / 10.0, 4.0 / 5.0, 8.0 / 9.0, 1.0, 1.0];
const A: [[f64; 6]; 7] = [
    [0.0; 6],
    [1.0 / 5.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    [3.0 / 40.0, 9.0 / 40.0, 0.0, 0.0, 0.0, 0.0],
    [44.0 / 45.0, -56.0 / 15.0, 32.0 / 9.0, 0.0, 0.0, 0.0],
    [
        19_372.0 / 6_561.0,
        -25_360.0 / 2_187.0,
        64_448.0 / 6_561.0,
        -212.0 / 729.0,
        0.0,
        0.0,
    ],
    [
        9_017.0 / 3_168.0,
        -355.0 / 33.0,
        46_732.0 / 5_247.0,
        49.0 / 176.0,
        -5_103.0 / 18_656.0,
        0.0,
    ],
    [
        35.0 / 384.0,
        0.0,
        500.0 / 1_113.0,
        125.0 / 192.0,
        -2_187.0 / 6_784.0,
        11.0 / 84.0,
    ],
];
/// The difference between the fifth-order step, which is the last row of
/// [`A`], and the fourth-order one, stage by stage.
const E: [f64; 7] = [
    71.0 / 57_600.0,
    0.0,
    -71.0 / 16_695.0,
    71.0 / 1_920.0,
    -17_253.0 / 339_200.0,
    22.0 / 525.0,
    -1.0 / 40.0,
];

/// Integrates `state` from `from` to `to`, reporting accepted `(time, state, rate)` steps via
/// `each` for curve drawing. On error, `state` holds the partial position reached.
pub fn run(
    rate: &mut impl FnMut(f64, &[f64], &mut [f64]),
    state: &mut [f64],
    (from, to): (f64, f64),
    accuracy: Accuracy,
    each: &mut impl FnMut(f64, &[f64], &[f64]),
) -> Result<(), Stopped> {
    let count = state.len();
    if !(from.is_finite() && to.is_finite()) || state.iter().any(|value| !value.is_finite()) {
        return Err(Stopped::Broke);
    }
    let mut stages = vec![vec![0.0; count]; 7];
    let mut trial = vec![0.0; count];
    let mut next = vec![0.0; count];
    rate(from, state, &mut stages[0]);
    if stages[0].iter().any(|value| !value.is_finite()) {
        return Err(Stopped::Broke);
    }
    each(from, state, &stages[0]);
    if from == to {
        return Ok(());
    }
    let direction = (to - from).signum();
    let tolerance = accuracy.0;
    let scale = |value: f64, other: f64| tolerance * (1.0 + value.abs().max(other.abs()));
    let norm = |values: &[f64], of: &[f64]| {
        (values
            .iter()
            .zip(of)
            .map(|(value, at)| (value / scale(*at, *at)).powi(2))
            .sum::<f64>()
            / count.max(1) as f64)
            .sqrt()
    };
    let mut step = {
        // Hairer, Nørsett and Wanner's first step: as far as the flow's
        // own speed and how fast that changes say a step can go.
        let size = norm(state, state);
        let speed = norm(&stages[0], state);
        let first = if size < 1e-5 || speed < 1e-5 {
            1e-6
        } else {
            0.01 * size / speed
        };
        let first = first.min((to - from).abs());
        for (index, value) in trial.iter_mut().enumerate() {
            *value = stages[0][index].mul_add(direction * first, state[index]);
        }
        rate(from + direction * first, &trial, &mut next);
        let change: Vec<f64> = next.iter().zip(&stages[0]).map(|(a, b)| a - b).collect();
        let bend = norm(&change, state) / first;
        let largest = speed.max(bend);
        let second = if largest <= 1e-15 {
            (first * 1e-3).max(1e-6)
        } else {
            (0.01 / largest).powf(0.2)
        };
        (100.0 * first).min(second).min((to - from).abs())
    };
    let mut time = from;
    let mut steps = 0_u64;
    loop {
        crate::work::checkpoint();
        steps += 1;
        if steps > MOST_STEPS {
            return Err(Stopped::Stuck);
        }
        let last = (to - time).abs() <= step;
        let length = if last { to - time } else { direction * step };
        if time + length == time {
            return Err(Stopped::Stuck);
        }
        for stage in 1..7 {
            for (index, value) in trial.iter_mut().enumerate() {
                let mut sum = 0.0;
                for (earlier, weight) in A[stage].iter().enumerate().take(stage) {
                    sum = stages[earlier][index].mul_add(*weight, sum);
                }
                *value = sum.mul_add(length, state[index]);
            }
            rate(time + C[stage] * length, &trial, &mut stages[stage]);
        }
        // The seventh stage was taken at the end of the step from the
        // fifth-order state itself, which is `trial` after the last stage.
        next.copy_from_slice(&trial);
        let error = {
            let mut total = 0.0;
            for index in 0..count {
                let mut sum = 0.0;
                for (stage, weight) in E.iter().enumerate() {
                    sum = stages[stage][index].mul_add(*weight, sum);
                }
                total += (sum * length / scale(state[index], next[index])).powi(2);
            }
            (total / count.max(1) as f64).sqrt()
        };
        if !error.is_finite() || next.iter().any(|value| !value.is_finite()) {
            // A step that ran off the end of the numbers may only have been
            // too long; one that is already as short as a step can be broke.
            if step <= f64::EPSILON * time.abs().max(1.0) * 16.0 {
                return Err(Stopped::Broke);
            }
            step *= 0.2;
            continue;
        }
        if error <= 1.0 {
            time = if last { to } else { time + length };
            state.copy_from_slice(&next);
            let (first, rest) = stages.split_at_mut(1);
            first[0].copy_from_slice(&rest[5]);
            each(time, state, &stages[0]);
            if last {
                return Ok(());
            }
        }
        let grow = if error == 0.0 {
            5.0
        } else {
            (0.9 * error.powf(-0.2)).clamp(0.2, 5.0)
        };
        step *= if error <= 1.0 { grow } else { grow.min(1.0) };
    }
}

/// Evaluates the cubic Hermite interpolant at `share` between two accepted steps using their
/// endpoint states and rates, matching the flow better than linear segments.
pub fn between(
    (start, end): (&[f64], &[f64]),
    (start_rate, end_rate): (&[f64], &[f64]),
    length: f64,
    share: f64,
) -> Vec<f64> {
    let s = share;
    let h00 = (2.0 * s - 3.0).mul_add(s * s, 1.0);
    let h10 = (s - 2.0).mul_add(s, 1.0) * s;
    let h01 = (3.0 - 2.0 * s) * s * s;
    let h11 = (s - 1.0) * s * s;
    start
        .iter()
        .zip(end)
        .zip(start_rate.iter().zip(end_rate))
        .map(|((a, b), (ra, rb))| h00 * a + h10 * length * ra + h01 * b + h11 * length * rb)
        .collect()
}

/// One step of the classical fourth-order method, as the card takes it.
#[cfg(test)]
pub fn classical_step(
    rate: &mut impl FnMut(f64, &[f64], &mut [f64]),
    time: f64,
    state: &mut [f64],
    length: f64,
) {
    let count = state.len();
    let mut k = vec![vec![0.0; count]; 4];
    let mut trial = vec![0.0; count];
    rate(time, state, &mut k[0]);
    for (stage, share) in [(1, 0.5), (2, 0.5), (3, 1.0)] {
        for index in 0..count {
            trial[index] = k[stage - 1][index].mul_add(share * length, state[index]);
        }
        rate(time + share * length, &trial, &mut k[stage]);
    }
    for index in 0..count {
        state[index] +=
            length / 6.0 * (k[0][index] + 2.0 * k[1][index] + 2.0 * k[2][index] + k[3][index]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decay(_: f64, state: &[f64], rate: &mut [f64]) {
        rate[0] = -state[0];
    }

    fn spring(_: f64, state: &[f64], rate: &mut [f64]) {
        rate[0] = state[1];
        rate[1] = -state[0];
    }

    fn run_plain(
        rate: &mut impl FnMut(f64, &[f64], &mut [f64]),
        state: &mut [f64],
        span: (f64, f64),
        accuracy: Accuracy,
    ) -> Result<(), Stopped> {
        run(rate, state, span, accuracy, &mut |_, _, _| {})
    }

    #[test]
    fn a_decay_ends_where_the_exponential_says_to_twelve_digits() {
        let mut state = [1.0];
        run_plain(&mut decay, &mut state, (0.0, 1.0), Accuracy::ANSWER).unwrap();
        assert!((state[0] - (-1.0_f64).exp()).abs() < 1e-12, "{}", state[0]);
    }

    #[test]
    fn a_spring_comes_round_again_after_a_whole_turn() {
        let mut state = [1.0, 0.0];
        let mut kept = 0;
        run(
            &mut spring,
            &mut state,
            (0.0, std::f64::consts::TAU),
            Accuracy::ANSWER,
            &mut |_, _, _| kept += 1,
        )
        .unwrap();
        assert!((state[0] - 1.0).abs() < 1e-10, "{state:?}");
        assert!(state[1].abs() < 1e-10, "{state:?}");
        assert!(kept > 2, "every kept step is told");
    }

    #[test]
    fn a_flow_runs_backwards_when_its_time_does() {
        let mut state = [1.0];
        run_plain(&mut decay, &mut state, (0.0, -2.0), Accuracy::ANSWER).unwrap();
        assert!((state[0] - 2.0_f64.exp()).abs() < 1e-10, "{}", state[0]);
    }

    #[test]
    fn a_flow_that_runs_away_in_finite_time_breaks() {
        // y' = y², from one, reaches infinity at one.
        let mut state = [1.0];
        let stopped = run_plain(
            &mut |_, state: &[f64], rate: &mut [f64]| rate[0] = state[0] * state[0],
            &mut state,
            (0.0, 2.0),
            Accuracy::PICTURE,
        );
        assert!(stopped.is_err(), "{stopped:?} at {state:?}");
    }

    #[test]
    fn the_curve_between_two_steps_follows_the_flow() {
        let mut kept: Vec<(f64, Vec<f64>, Vec<f64>)> = Vec::new();
        let mut state = [1.0, 0.0];
        run(
            &mut spring,
            &mut state,
            (0.0, 3.0),
            Accuracy::PICTURE,
            &mut |time, at, rate| kept.push((time, at.to_vec(), rate.to_vec())),
        )
        .unwrap();
        for pair in kept.windows(2) {
            let (t0, a, ra) = &pair[0];
            let (t1, b, rb) = &pair[1];
            let middle = between((a, b), (ra, rb), t1 - t0, 0.5);
            let t = (t0 + t1) / 2.0;
            assert!((middle[0] - t.cos()).abs() < 1e-4, "{t}: {middle:?}");
        }
    }

    #[test]
    fn the_cards_steps_agree_with_the_processors_where_the_flow_is_calm() {
        let steps = card_steps(std::f64::consts::PI);
        let length = std::f64::consts::PI / steps as f64;
        let mut state = [1.0, 0.0];
        for step in 0..steps {
            classical_step(&mut spring, step as f64 * length, &mut state, length);
        }
        assert!((state[0] + 1.0).abs() < 1e-8, "{state:?}");
        assert_eq!(card_steps(1.0), 128);
        assert_eq!(card_steps(f64::NAN), 0);
    }
}
