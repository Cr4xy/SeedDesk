// A shape in space, as the orbit camera sees it.
//
// `crate::shader` writes the typed line in front of this as `fn probe`,
// whose value is below nought inside the shape and above it outside: the
// difference of an equation's two sides, the value of an expression, or how
// far an escape got short of its count. Here every pixel casts its ray
// through the box the shape is looked for in and samples `probe` along it.
// Where the probe says how far the shape is at least — an escape whose
// names' slopes were worked out with them — the ray leaps most of that way;
// everywhere else it goes on in equal steps and finds the first place it
// goes inside more closely by halving. The surface there is lit by which
// way it faces — the way out of it an escape's slopes say, or the way the
// probe's value rises across it, felt half a sample apart — and by how
// open it stands, from how far the shape is a little way out along that, so
// any shape that can be written as a value at every point of space is drawn
// the same way.
//
// Everything is in the picture's own pixels and in single precision, which
// a shape on the screen is never fine enough to need more than.

// What a shape says at one point of space.
struct Probe {
    // Below nought inside the shape, above it outside.
    value: R,
    // How far the shape is at least, from a point outside it, or below
    // nought where that is not known.
    distance: R,
    // Where between the calculator's deeper and lighter curve colour the
    // surface is painted, from nought to one, or below nought for the curve
    // colour itself.
    shade: R,
    // The way out of the shape, as its value grows fastest, where the probe
    // works that out itself, or nought.
    facing: vec3<R>,
}

// The slopes of the three coordinates of space themselves.
const UNIT_X: vec3<R> = vec3<R>(1.0, 0.0, 0.0);
const UNIT_Y: vec3<R> = vec3<R>(0.0, 1.0, 0.0);
const UNIT_Z: vec3<R> = vec3<R>(0.0, 0.0, 1.0);

// Of the distance an escape's estimate gives, the share a ray leaps: the
// estimate is close to the truth near the shape and may be more than it,
// and a leap too far would pass over a thin part of it.
const LEAP_SHARE: R = 0.6;

// The least a ray leaps where the distance is known, in samples at its
// distance — a pixel, or half of one where four points inside each pixel
// are worked out: one that lands inside halves its way back onto the
// surface.
const LEAST_LEAP_PIXELS: R = 0.5;

// How close a ray comes to a shape whose distance it knows, in samples at
// that distance, before it counts as met: well within one, so the finest
// buds of a fractal stand out rather than melting into each other.
const MET_PIXELS: R = 0.25;

// How far apart, in samples at its distance, the points the surface's
// facing is felt at stand: half of one, so the facing keeps the detail a
// sample shows, while four samples inside a pixel smooth what is finer.
const FACING_PIXELS: R = 0.5;

// How far out along the surface's facing, as a share of how far the box
// reaches, the first of the points that say how open it stands is; each
// further one twice as far. Close, so the clefts between a fractal's buds
// darken rather than its whole body.
const SHADING_SHARE: R = 0.02;

// How much of the way to a point out along the facing an escape's estimate
// says is clear: it is about half the true distance from an open surface.
const ESTIMATE_SHARE: R = 0.5;

// The least size an escape's names come to on their way that is painted in
// the deepest curve colour, and the one painted in the lightest.
const TRAP_DEEPEST: R = 0.35;
const TRAP_LIGHTEST: R = 1.15;

// How large the slopes of an escape's names grow before they are made
// smaller together, and its logarithm.
const SLOPE_LIMIT: R = 1e8;
const LN_SLOPE_LIMIT: R = 18.420680743952367;

// The largest part of a slope, whatever its sign.
fn largest_part(slope: vec3<R>) -> R {
    let size = abs(slope);
    return max(max(size.x, size.y), size.z);
}

// Where an escape's names ended as the probe at one point: whether they ran
// away and after how many steps, how far from nought they were then and a
// step before, `rise` the way that size grows as the point moves, made
// smaller by the power of e `shrunk`, the least size they had on the way,
// and the whole count.
//
// Its value outside is the count it got short by, smooth across the steps:
// each step raises the size to about the power `p` the last step did, so a
// size that ran past `ESCAPED` by a power of `p` of the way ran away that
// share of a step sooner. Where the names grew by a power of at least one
// and a half, the size's slope says how far the points that never run away
// are at least — half the size's logarithm over how fast it grows, the
// estimate of an escape's distance — and nowhere else.
fn escape_probe(
    escaped: bool,
    taken: u32,
    size: R,
    before: R,
    rise: vec3<R>,
    shrunk: R,
    trap: R,
    times: R,
    measured: bool,
) -> Probe {
    // A power's names stay about one from nought along the edge of the
    // points that never run away: the closer to nought they came, the
    // deeper the colour.
    let shade = smoothstep(TRAP_DEEPEST, TRAP_LIGHTEST, trap);
    if (!escaped) {
        return Probe(R(-0.5), R(-1.0), shade, vec3<R>(R(0.0)));
    }
    let ln_size = R(log2_r(size)) * LN_2;
    let ln_before = R(log2_r(before)) * LN_2;
    let power = ln_size / ln_before;
    let steady = 0u < taken && R(1.0) < before && R(1.5) <= power && is_finite(power);
    var count = smooth_escape(taken, size);
    if (steady) {
        let past = R(log2_r(ln_size / (R(log2_r(ESCAPED)) * LN_2)));
        count = R(taken) - past / R(log2_r(power));
    }
    var distance = R(-1.0);
    var facing = vec3<R>(R(0.0));
    let growth = length(rise);
    if (measured && R(0.0) < growth && is_finite(growth)) {
        facing = rise / growth;
        // Worked out as a logarithm, so slopes made smaller many times over
        // still say how far a point very close to the shape is.
        let estimate = ln_r(R(0.5) * size * ln_size) - ln_r(growth) - shrunk;
        if (steady && is_finite(estimate)) {
            distance = exp_r(estimate);
        }
    }
    return Probe(max(times + R(0.5) - count, R(0.5)), distance, shade, facing);
}

// One over each part of a direction, large rather than infinite along an
// axis it does not move along.
fn reciprocal(direction: vec3<R>) -> vec3<R> {
    let tiny = R(1e-20);
    return vec3<R>(
        R(1.0) / select(direction.x, tiny, abs(direction.x) < tiny),
        R(1.0) / select(direction.y, tiny, abs(direction.y) < tiny),
        R(1.0) / select(direction.z, tiny, abs(direction.z) < tiny),
    );
}

// The colour a surface facing `normal` is lit with, seen along `direction`,
// painted at `shade` of the way from the deeper curve colour to the lighter
// one, darkened where it stands less `open` to the light, and faded towards
// the plot's face the further into the box it stands.
fn lit(normal: vec3<R>, direction: vec3<R>, far: f32, shade: R, open: R) -> vec4<f32> {
    let light = normalize(
        view.up_middle_down.xyz * R(0.6) - view.right_middle_across.xyz * R(0.35) - direction * R(0.7),
    );
    let turned = f32(dot(normal, light));
    let facing = max(turned, 0.0);
    // Light that wraps a little round the surface, so faces turned away
    // from it still show their shape.
    let wrapped = 0.5 + 0.5 * turned;
    let towards = normalize(light - direction);
    let shine = pow(f32(max(dot(normal, towards), R(0.0))), 24.0);
    var colour = CURVE_COLOUR;
    if (R(0.0) <= shade) {
        let deeper = CURVE_COLOUR * 0.6;
        let lighter = CURVE_COLOUR * (255.0 / max(max(CURVE_COLOUR.x, CURVE_COLOUR.y), CURVE_COLOUR.z));
        colour = mix(deeper, lighter, f32(clamp(shade, R(0.0), R(1.0))));
    }
    let openness = f32(clamp(open, R(0.0), R(1.0)));
    let face = colour * (0.1 + 0.7 * facing + 0.35 * wrapped) * (0.35 + 0.65 * openness)
        + vec3<f32>(255.0) * (0.35 * shine * openness);
    let faded = mix(clamp(face, vec3<f32>(0.0), vec3<f32>(255.0)), PLOT_BACKGROUND, 0.45 * far);
    return vec4<f32>(
        whole_channel(faded.x),
        whole_channel(faded.y),
        whole_channel(faded.z),
        1.0,
    );
}

// Where the ray is in its search: stepping through the box, halving onto
// the surface, feeling which way the surface faces, or how open it stands.
const STEPPING: u32 = 0u;
const HALVING: u32 = 1u;
const FACING: u32 = 2u;
const SHADING: u32 = 3u;

// One of the four corners of a tetrahedron about nought the surface's
// facing is felt towards: together they cancel, and each one's value times
// its corner adds up to the way the value rises.
fn corner(index: u32) -> vec3<R> {
    if (index == 0u) {
        return vec3<R>(1.0, -1.0, -1.0);
    }
    if (index == 1u) {
        return vec3<R>(-1.0, -1.0, 1.0);
    }
    if (index == 2u) {
        return vec3<R>(-1.0, 1.0, -1.0);
    }
    return vec3<R>(1.0, 1.0, 1.0);
}

// How far a probe says the shape is, from a point `apart` from where the
// ray met it: its estimate, nought inside, and `apart` itself where it
// gives none.
fn known_distance(found: Probe, apart: R) -> R {
    if (found.value < R(0.0)) {
        return R(0.0);
    }
    return select(apart, found.distance, R(0.0) <= found.distance);
}

fn colour_pixel(across: R, down: R) -> vec4<f32> {
    let forward = view.forward_focal_down.xyz;
    let right = view.right_middle_across.xyz;
    let up = view.up_middle_down.xyz;
    let eye = view.eye_focal_across.xyz;
    let direction = normalize(
        forward
            + right * ((across - view.right_middle_across.w) / view.eye_focal_across.w)
            - up * ((down - view.up_middle_down.w) / view.forward_focal_down.w),
    );
    let reach = view.along_reach.y;
    // Where the ray enters and leaves the box.
    let inverse = reciprocal(direction);
    let low = (vec3<R>(-reach) - eye) * inverse;
    let high = (vec3<R>(reach) - eye) * inverse;
    let entering = min(low, high);
    let leaving = max(low, high);
    let near = max(max(max(entering.x, entering.y), entering.z), R(0.0));
    let far = min(min(leaving.x, leaving.y), leaving.z);
    if (!(far > near)) {
        return NONE;
    }
    let step = (far - near) / R(SOLID_STEPS);
    // How wide one sample is one unit in front of the eye: a pixel, or half
    // of one where four points inside each pixel are worked out.
    let pixel = R(1.0) / (view.eye_focal_across.w * sqrt(view.corner_nought_samples.w));
    // The shape is worked out in one place only, however the search goes
    // on: a card writes a call out again wherever it stands, and a shape
    // can be long, so one place keeps the shader as short as its shape.
    var stage = STEPPING;
    var samples = 0u;
    var halving = 0u;
    var probe_index = 0u;
    var before = near;
    var after = near;
    var middle = near;
    var at = eye + direction * near;
    var point = at;
    // Whether the last point outside the shape knew how far it was, and the
    // shade it was painted with.
    var measured = false;
    var shade = R(-1.0);
    var apart = R(0.0);
    var rise = vec3<R>(R(0.0));
    var turned = vec3<R>(R(0.0));
    var normal = -direction;
    // How fast the value rises across the surface, which turns a value
    // further out into about how far the shape is from there.
    var steepness = R(0.0);
    var hidden = R(0.0);
    loop {
        let found = probe(point.x, point.y, point.z);
        let inside = found.value < R(0.0);
        if (stage == STEPPING) {
            if (inside) {
                if (samples == 0u) {
                    // The box cuts the shape: the cut face is the box's own.
                    let cut = abs(at) - vec3<R>(reach);
                    var face = vec3<R>(R(0.0), R(0.0), sign(at.z));
                    if (cut.x >= cut.y && cut.x >= cut.z) {
                        face = vec3<R>(sign(at.x), R(0.0), R(0.0));
                    } else if (cut.y >= cut.z) {
                        face = vec3<R>(R(0.0), sign(at.y), R(0.0));
                    }
                    return lit(face, direction, 0.0, R(-1.0), R(1.0));
                }
                stage = HALVING;
            } else {
                measured = R(0.0) <= found.distance;
                shade = found.shade;
                before = after;
                let footprint = after * pixel;
                samples = samples + 1u;
                // A ray that comes close enough to a shape that says how far
                // it is meets it there, and so does one that spent all its
                // samples coming closer to it.
                let met = measured
                    && (found.distance < footprint * MET_PIXELS || samples > SOLID_SAMPLES);
                if (!met) {
                    if (samples > SOLID_SAMPLES || before >= far) {
                        return NONE;
                    }
                    var leap = step;
                    if (measured) {
                        leap = max(found.distance * LEAP_SHARE, footprint * LEAST_LEAP_PIXELS);
                    }
                    after = min(before + leap, far);
                    point = eye + direction * after;
                    continue;
                }
                halving = SOLID_HALVINGS;
            }
        } else if (stage == HALVING) {
            if (inside) {
                after = middle;
            } else {
                before = middle;
                measured = R(0.0) <= found.distance;
                shade = found.shade;
            }
            halving = halving + 1u;
        } else if (stage == FACING) {
            // The way the shape rises across the surface, from its value at
            // the corners of a small tetrahedron about it, and the way out
            // of it there where the probe says.
            rise = rise + corner(probe_index) * found.value;
            turned = turned + found.facing;
            probe_index = probe_index + 1u;
            if (probe_index < SOLID_FACINGS) {
                point = at + corner(probe_index) * apart;
                continue;
            }
            let size = length(rise);
            if (size > R(0.0) && is_finite(size)) {
                normal = rise / size;
                steepness = size / (R(4.0) * apart);
            }
            let turn = length(turned);
            if (turn > R(0.0) && is_finite(turn)) {
                normal = turned / turn;
            }
            stage = SHADING;
            probe_index = 0u;
            point = at + normal * (reach * SHADING_SHARE);
            continue;
        } else {
            // How much of the way out to each point the shape stands in.
            let out = reach * SHADING_SHARE * R(1u << probe_index);
            var clear = out;
            if (measured) {
                clear = known_distance(found, out * ESTIMATE_SHARE) / ESTIMATE_SHARE;
            } else if (R(0.0) < steepness) {
                clear = found.value / steepness;
            }
            hidden = hidden + (out - clamp(clear, R(0.0), out)) / out / R(1u << probe_index);
            probe_index = probe_index + 1u;
            if (probe_index < SOLID_SHADINGS) {
                point = at + normal * (reach * SHADING_SHARE * R(1u << probe_index));
                continue;
            }
            break;
        }
        if (halving < SOLID_HALVINGS) {
            middle = (before + after) * R(0.5);
            point = eye + direction * middle;
            continue;
        }
        // The surface: felt from the last point outside it.
        stage = FACING;
        at = eye + direction * before;
        apart = max(before * pixel * FACING_PIXELS, reach * R(1e-5));
        probe_index = 0u;
        point = at + corner(0u) * apart;
    }
    return lit(
        normal,
        direction,
        f32((before - near) / (far - near)),
        shade,
        R(1.0) - hidden * R(0.7),
    );
}
