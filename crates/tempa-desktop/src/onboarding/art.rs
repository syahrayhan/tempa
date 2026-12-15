//! Animated illustrations for the onboarding steps, drawn from plain GPUI
//! elements and Lucide icons so they follow the active theme.
//!
//! Every loop runs through [`AnimationExt`], which renders a still frame when
//! the system asks for reduced motion: the start of a loop, the end of a
//! one-shot. Each loop is therefore designed to read well at `t = 0`. Loops
//! that belong together share a duration and use `repeat_synced`, which
//! phase-locks them to one clock.

use std::f32::consts::{PI, TAU};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, BoxShadow, Div, ElementId, Hsla, IntoElement,
    ParentElement as _, SharedString, Styled as _, Transformation, div, img, linear_color_stop,
    linear_gradient, px, radians, size,
};

use super::Look;
use crate::theme;

/// A loop of `secs` seconds, phase-locked to every other loop of that length.
fn cycle(secs: f32) -> Animation {
    Animation::new(Duration::from_secs_f32(secs)).repeat_synced()
}

/// A one-shot of `ms` milliseconds that eases out.
pub(super) fn once(ms: u64) -> Animation {
    Animation::new(Duration::from_millis(ms)).with_easing(ease_out)
}

/// Cubic ease-out.
pub(super) fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

/// Smoothstep on `0..=1`.
fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// `0` at `t = 0`, `1` at `t = 0.5`, back to `0` at `t = 1`.
fn wave(t: f32) -> f32 {
    0.5 - 0.5 * (t * TAU).cos()
}

fn id(prefix: &str, ix: usize) -> ElementId {
    SharedString::from(format!("{prefix}-{ix}")).into()
}

/// Places a `w` × `h` box with its centre at (`x`, `y`).
fn centred(el: Div, x: f32, y: f32, w: f32, h: f32) -> Div {
    el.absolute()
        .left(px(x - w / 2.))
        .top(px(y - h / 2.))
        .w(px(w))
        .h(px(h))
}

/// The framed backdrop every illustration is drawn on.
fn stage(look: &Look, w: f32, h: f32) -> Div {
    div()
        .relative()
        .flex_none()
        .w(px(w))
        .h(px(h))
        .overflow_hidden()
        .rounded(look.radius)
        .border_1()
        .border_color(look.border)
        .bg(linear_gradient(
            180.,
            linear_color_stop(look.accent_surface, 0.),
            linear_color_stop(look.accent.alpha(0.), 1.),
        ))
}

/// A rounded tile holding one accent icon, with a soft accent glow.
fn tile(look: &Look, icon: IconName, side: f32, icon_side: f32) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(side * 0.28))
        .border_1()
        .border_color(look.accent.alpha(0.55))
        .bg(look.surface)
        .shadow(vec![
            BoxShadow::new(px(0.), px(6.), look.accent.alpha(0.22)).blur_radius(px(22.)),
        ])
        .child(Icon::new(icon).size(px(icon_side)).text_color(look.accent))
}

/// A soft disc of accent light that breathes around (`x`, `y`).
fn halo(key: &str, look: &Look, x: f32, y: f32, side: f32, secs: f32) -> impl IntoElement {
    let accent = look.accent;
    centred(
        div().rounded_full().bg(accent.alpha(0.08)),
        x,
        y,
        side,
        side,
    )
    .with_animation(
        SharedString::from(format!("{key}-halo")),
        cycle(secs),
        move |d, t| {
            let s = side * (0.86 + 0.24 * wave(t));
            d.left(px(x - s / 2.))
                .top(px(y - s / 2.))
                .w(px(s))
                .h(px(s))
                .bg(accent.alpha(0.07 + 0.12 * wave(t)))
        },
    )
}

/// A ring that grows from `from` to `to` around (`x`, `y`) and fades out.
/// `offset` shifts its phase, so two rings can alternate.
#[allow(clippy::too_many_arguments)]
fn ripple(
    key: &str,
    color: Hsla,
    x: f32,
    y: f32,
    from: f32,
    to: f32,
    secs: f32,
    offset: f32,
) -> impl IntoElement {
    let ring = move |p: f32, d: Div| {
        let s = from + (to - from) * p;
        d.left(px(x - s / 2.))
            .top(px(y - s / 2.))
            .w(px(s))
            .h(px(s))
            .border_color(color.alpha(0.45 * (1. - p)))
    };
    ring(
        offset,
        div()
            .absolute()
            .rounded_full()
            .border_1()
            .border_color(color),
    )
    .with_animation(
        SharedString::from(key.to_owned()),
        cycle(secs),
        move |d, t| ring((t + offset).fract(), d),
    )
}

/// A small icon tile that floats up and down around (`x`, `y`).
fn satellite(key: &str, look: &Look, icon: IconName, x: f32, y: f32, phase: f32) -> AnyElement {
    let side = 40.;
    centred(tile(look, icon, side, 18.), x, y, side, side)
        .with_animation(
            SharedString::from(format!("{key}-float")),
            cycle(3.6),
            move |d, t| {
                let dy = 5. * ((t + phase) * TAU).sin();
                d.top(px(y - side / 2. + dy))
            },
        )
        .into_any_element()
}

// ----- Welcome: the forge ---------------------------------------------------

/// Agents orbiting the forge on the welcome step: label and icon.
const ORBIT: [(&str, IconName); 4] = [
    ("Claude Code", IconName::Sparkles),
    ("Antigravity", IconName::Rocket),
    ("Codex", IconName::SquareTerminal),
    ("OpenCode", IconName::Bot),
];

/// Swing of the hammer, in radians, over one strike.
fn hammer_angle(t: f32) -> f32 {
    if t < 0.6 {
        -0.65 * smooth(t / 0.6)
    } else if t < 0.7 {
        -0.65 + 1.05 * smooth((t - 0.6) / 0.1)
    } else {
        0.4 * (1. - smooth((t - 0.7) / 0.3))
    }
}

/// Where the hammer hits the anvil within one strike.
const STRIKE: f32 = 0.68;

/// An anvil with a hammer striking sparks, and the agents Tempa runs
/// circling it.
pub(super) fn forge(look: &Look) -> AnyElement {
    let (w, h) = (600., 228.);
    let (cx, cy) = (w / 2., 118.);
    let strike_secs = 1.8;
    let accent = look.accent;
    let spark_colors = [look.accent, look.warning];

    let sparks = (0..8).map(move |i| {
        let angle = -PI * (0.12 + 0.76 * i as f32 / 7.);
        let color = spark_colors[i % 2];
        let (ox, oy) = (cx + 4., cy - 34.);
        centred(div().rounded_full().bg(color.alpha(0.)), ox, oy, 4., 4.).with_animation(
            id("spark", i),
            cycle(strike_secs),
            move |d, t| {
                if t < STRIKE {
                    return d.bg(color.alpha(0.));
                }
                let p = (t - STRIKE) / (1. - STRIKE);
                let dist = 10. + 52. * ease_out(p) * (0.75 + 0.25 * ((i * 7 % 5) as f32 / 4.));
                let x = ox + angle.cos() * dist;
                let y = oy + angle.sin() * dist + 26. * p * p;
                let s = 4.5 - 2. * p;
                d.left(px(x - s / 2.))
                    .top(px(y - s / 2.))
                    .w(px(s))
                    .h(px(s))
                    .bg(color.alpha(1. - p))
            },
        )
    });

    let (rx, ry, chip_w, chip_h) = (214., 80., 126., 30.);
    let chips = ORBIT.iter().enumerate().map(move |(i, &(label, icon))| {
        let base = PI / 4. + i as f32 * TAU / ORBIT.len() as f32;
        let place = move |a: f32, d: Div| {
            let (x, y) = (cx + rx * a.cos(), cy + ry * a.sin());
            // Chips at the back (top of the ellipse) dim, as if behind the anvil.
            let depth = 0.5 + 0.5 * a.sin();
            d.left(px(x - chip_w / 2.))
                .top(px(y - chip_h / 2.))
                .opacity(0.45 + 0.55 * depth)
        };
        place(
            base,
            h_flex()
                .absolute()
                .w(px(chip_w))
                .h(px(chip_h))
                .px_2()
                .gap_1p5()
                .items_center()
                .justify_center()
                .rounded(px(999.))
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .text_xs()
                .font_medium()
                .text_color(look.foreground)
                .child(Icon::new(icon).size(px(13.)).text_color(accent))
                .child(label),
        )
        .with_animation(id("orbit", i), cycle(28.), move |d, t| {
            place(base + t * TAU, d)
        })
    });

    let hammer_side = 42.;
    stage(look, w, h)
        .child(halo("forge", look, cx, cy + 4., 170., 3.6))
        .child(ripple(
            "forge-ring-a",
            accent,
            cx,
            cy + 4.,
            86.,
            230.,
            3.6,
            0.,
        ))
        .child(ripple(
            "forge-ring-b",
            accent,
            cx,
            cy + 4.,
            86.,
            230.,
            3.6,
            0.5,
        ))
        .children(sparks)
        .child(centred(
            tile(look, IconName::Anvil, 84., 46.),
            cx,
            cy + 4.,
            84.,
            84.,
        ))
        .child(
            centred(div(), cx + 40., cy - 52., hammer_side, hammer_side).child(
                Icon::new(IconName::Hammer)
                    .size(px(hammer_side))
                    .text_color(look.foreground)
                    .with_animation("hammer", cycle(strike_secs), |icon, t| {
                        icon.transform(Transformation::rotate(radians(hammer_angle(t))))
                    }),
            ),
        )
        .children(chips)
        .into_any_element()
}

// ----- How it works: the pipeline -------------------------------------------

/// The stops of a task through Tempa: icon, title, detail.
const PIPELINE: [(IconName, &str, &str); 4] = [
    (
        IconName::MessageSquareText,
        "You ask",
        "Plain words or /commands",
    ),
    (
        IconName::Bot,
        "An agent works",
        "Claude, Codex, Antigravity…",
    ),
    (
        IconName::GitBranch,
        "In its own worktree",
        "Your branch stays untouched",
    ),
    (
        IconName::GitMerge,
        "You review & merge",
        "Diff, checkpoints, PR",
    ),
];

const PIPE_X: [f32; 4] = [90., 250., 410., 570.];
const PIPE_Y: f32 = 60.;
/// Segments per loop: three moves between the four stops plus a rest.
const PIPE_SPAN: f32 = 3.7;

/// Where the travelling pulse is at `t`: it rests at each stop, then glides
/// to the next, and holds at the last before the loop restarts.
fn pulse_x(t: f32) -> f32 {
    let u = t * PIPE_SPAN;
    if u >= 3. {
        return PIPE_X[3];
    }
    let k = u.floor() as usize;
    let f = u - k as f32;
    let glide = smooth((f - 0.3) / 0.7);
    PIPE_X[k] + (PIPE_X[k + 1] - PIPE_X[k]) * glide
}

/// The four stops a task goes through, with a pulse carrying it along.
pub(super) fn pipeline(look: &Look) -> AnyElement {
    let (w, h) = (660., 156.);
    let secs = 6.5;
    let (accent, border, muted) = (look.accent, look.border, look.muted);
    let line = |x0: f32, x1: f32| {
        div()
            .absolute()
            .left(px(x0))
            .top(px(PIPE_Y - 1.))
            .w(px(x1 - x0))
            .h(px(2.))
            .rounded(px(1.))
    };
    let first = PIPE_X[0];

    let nodes = PIPELINE
        .iter()
        .enumerate()
        .map(move |(i, &(icon, title, detail))| {
            let x = PIPE_X[i];
            let lit = move |t: f32, d: Div| {
                let on = pulse_x(t) >= x - 2.;
                d.border_color(if on { accent } else { border })
                    .text_color(if on { accent } else { muted })
            };
            let node = lit(
                0.,
                centred(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(16.))
                        .border_1()
                        .bg(look.surface),
                    x,
                    PIPE_Y,
                    56.,
                    56.,
                )
                .child(Icon::new(icon).size(px(24.))),
            )
            .with_animation(id("pipe-node", i), cycle(secs), move |d, t| lit(t, d));
            let caption = v_flex()
                .absolute()
                .left(px(x - 76.))
                .top(px(PIPE_Y + 36.))
                .w(px(152.))
                .items_center()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(look.foreground)
                        .child(title),
                )
                .child(div().text_xs().text_color(look.muted).child(detail));
            div().child(node).child(caption)
        });

    stage(look, w, h)
        .child(line(first, PIPE_X[3]).bg(border))
        .child(
            line(first, first + 1.)
                .bg(accent.alpha(0.7))
                .with_animation("pipe-fill", cycle(secs), move |d, t| {
                    d.w(px((pulse_x(t) - first).max(1.)))
                }),
        )
        .children(nodes)
        .child(
            centred(
                div().rounded_full().bg(accent).shadow(vec![
                    BoxShadow::new(px(0.), px(0.), accent.alpha(0.7)).blur_radius(px(12.)),
                ]),
                first,
                PIPE_Y,
                12.,
                12.,
            )
            .with_animation("pipe-pulse", cycle(secs), move |d, t| {
                d.left(px(pulse_x(t) - 6.))
            }),
        )
        .into_any_element()
}

// ----- Permissions: the shield ----------------------------------------------

/// A shield with the things Tempa asks about floating around it, each sending
/// a request in.
pub(super) fn shield(look: &Look) -> AnyElement {
    let (w, h) = (600., 176.);
    let (cx, cy) = (w / 2., h / 2.);
    let accent = look.accent;
    let sats = [
        (IconName::BellRing, 130., 54.),
        (IconName::FolderLock, 470., 54.),
        (IconName::SquareTerminal, 130., 122.),
        (IconName::GitBranch, 470., 122.),
    ];
    let secs = 3.2;

    let beams = sats.iter().enumerate().map(move |(i, &(_, sx, sy))| {
        let phase = i as f32 * 0.25;
        let place = move |t: f32, d: Div| {
            let p = (t + phase).fract();
            let (x, y) = (sx + (cx - sx) * p, sy + (cy - sy) * p);
            d.left(px(x - 3.))
                .top(px(y - 3.))
                .bg(accent.alpha((p * PI).sin()))
        };
        place(0., div().absolute().size(px(6.)).rounded_full()).with_animation(
            id("beam", i),
            cycle(secs),
            move |d, t| place(t, d),
        )
    });

    let bell_side = 40.;
    let satellites = sats.iter().enumerate().map(|(i, &(icon, x, y))| {
        if icon == IconName::BellRing {
            // The bell rings: a quick wiggle at the start of each loop.
            return centred(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(bell_side * 0.28))
                    .border_1()
                    .border_color(accent.alpha(0.55))
                    .bg(look.surface),
                x,
                y,
                bell_side,
                bell_side,
            )
            .child(
                Icon::new(icon)
                    .size(px(18.))
                    .text_color(accent)
                    .with_animation("bell", cycle(secs), |icon, t| {
                        let ring = (1. - t * 3.).max(0.);
                        let angle = 0.45 * ring * (t * TAU * 9.).sin();
                        icon.transform(Transformation::rotate(radians(angle)))
                    }),
            )
            .into_any_element();
        }
        satellite(&format!("sat-{i}"), look, icon, x, y, i as f32 * 0.3)
    });

    stage(look, w, h)
        .child(halo("shield", look, cx, cy, 150., secs))
        .child(ripple("shield-ring-a", accent, cx, cy, 80., 200., secs, 0.))
        .child(ripple(
            "shield-ring-b",
            accent,
            cx,
            cy,
            80.,
            200.,
            secs,
            0.5,
        ))
        .children(beams)
        .child(centred(
            tile(look, IconName::ShieldCheck, 76., 40.),
            cx,
            cy,
            76.,
            76.,
        ))
        .children(satellites)
        .into_any_element()
}

// ----- Sign in: keys to separate accounts -----------------------------------

/// Where the key is at `t` and how visible: it flies to the top account,
/// fades, flies to the bottom one, fades.
fn key_flight(t: f32, from: (f32, f32), top: (f32, f32), bottom: (f32, f32)) -> (f32, f32, f32) {
    let (half, target) = if t < 0.5 { (t, top) } else { (t - 0.5, bottom) };
    let p = (half / 0.4).min(1.);
    let e = smooth(p);
    let x = from.0 + (target.0 - from.0) * e;
    let y = from.1 + (target.1 - from.1) * e - 22. * (p * PI).sin();
    let alpha = if half < 0.4 {
        1.
    } else {
        1. - (half - 0.4) / 0.1
    };
    (x, y, alpha)
}

/// Whether the account at `slot` (0 top, 1 bottom) shows as signed in at `t`.
fn unlocked(slot: usize, t: f32) -> bool {
    match slot {
        0 => (0.38..0.96).contains(&t),
        _ => !(0.46..0.88).contains(&t),
    }
}

/// Tempa handing a key to each provider account it signs in on its own.
pub(super) fn keys(look: &Look) -> AnyElement {
    let (w, h) = (600., 176.);
    let secs = 4.4;
    let from = (148., h / 2.);
    let slots = [(452., 56.), (452., 120.)];
    let (accent, added, muted) = (look.accent, look.added, look.muted);
    let names = ["Claude Code · Work", "Antigravity · Personal"];

    let trail = slots.iter().enumerate().flat_map(move |(s, &(tx, ty))| {
        (1..10).map(move |i| {
            let p = i as f32 / 10.;
            let x = from.0 + (tx - 92. - from.0) * p;
            let y = from.1 + (ty - from.1) * smooth(p) - 22. * (p * PI).sin();
            let _ = s;
            centred(div().rounded_full().bg(muted.alpha(0.35)), x, y, 3., 3.)
        })
    });

    let accounts = slots.iter().enumerate().map(move |(slot, &(x, y))| {
        let lock = Icon::new(IconName::LockKeyhole)
            .size(px(15.))
            .text_color(muted)
            .with_animation(id("lock", slot), cycle(secs), move |icon, t| {
                if unlocked(slot, t) {
                    icon.path(IconName::LockKeyholeOpen.path())
                        .text_color(added)
                } else {
                    icon.path(IconName::LockKeyhole.path()).text_color(muted)
                }
            });
        let dot = div().size(px(7.)).rounded_full().bg(muted).with_animation(
            id("dot", slot),
            cycle(secs),
            move |d, t| d.bg(if unlocked(slot, t) { added } else { muted }),
        );
        centred(
            h_flex()
                .px_3()
                .gap_2()
                .items_center()
                .rounded(px(12.))
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .child(lock)
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .font_medium()
                        .text_color(look.foreground)
                        .child(names[slot]),
                )
                .child(dot),
            x,
            y,
            188.,
            40.,
        )
    });

    let key = centred(div(), from.0, from.1, 24., 24.)
        .child(
            Icon::new(IconName::KeyRound)
                .size(px(22.))
                .text_color(accent),
        )
        .with_animation("key", cycle(secs), move |d, t| {
            let (x, y, alpha) = key_flight(
                t,
                from,
                (slots[0].0 - 96., slots[0].1),
                (slots[1].0 - 96., slots[1].1),
            );
            d.left(px(x - 12.)).top(px(y - 12.)).opacity(alpha)
        });

    stage(look, w, h)
        .child(halo("keys", look, from.0 - 52., from.1, 120., secs))
        .children(trail)
        .child(
            centred(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(18.))
                    .border_1()
                    .border_color(accent.alpha(0.55))
                    .bg(look.surface)
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(6.), accent.alpha(0.22)).blur_radius(px(22.)),
                    ]),
                from.0 - 52.,
                from.1,
                68.,
                68.,
            )
            .child(img(theme::logo_image()).size(px(44.)).rounded(px(10.))),
        )
        .child(key)
        .children(accounts)
        .into_any_element()
}

// ----- Ready: lift-off -------------------------------------------------------

/// A rocket climbing through falling stars.
pub(super) fn launch(look: &Look) -> AnyElement {
    let (w, h) = (600., 176.);
    let (cx, cy) = (w / 2., 78.);
    let (accent, warning, muted) = (look.accent, look.warning, look.muted);

    // Stars at fixed columns, falling at their own pace.
    let stars = (0..14).map(move |i| {
        let x = 30. + (i as f32 * 157.) % (w - 60.);
        let y0 = (i as f32 * 61.) % h;
        let s = 2. + (i % 3) as f32;
        let fall = move |t: f32, d: Div| {
            let y = (y0 + t * h) % h;
            d.top(px(y))
        };
        fall(
            0.,
            div()
                .absolute()
                .left(px(x))
                .size(px(s))
                .rounded_full()
                .bg(muted.alpha(0.55)),
        )
        .with_animation(
            id("star", i),
            cycle(2.4 + (i % 4) as f32 * 0.6),
            move |d, t| fall(t, d),
        )
    });

    // Exhaust streaks below the rocket, flickering.
    let flames = (0..3).map(move |i| {
        let x = cx - 9. + i as f32 * 9.;
        let base = if i == 1 { 30. } else { 20. };
        let color = if i == 1 { warning } else { accent };
        let streak = move |t: f32, d: Div| {
            let flicker = 0.75 + 0.25 * ((t * 7. + i as f32 * 0.33) * TAU).sin();
            let lift = 5. * (t * TAU).sin();
            let len = base * flicker;
            d.top(px(cy + 26. + lift)).h(px(len))
        };
        streak(
            0.,
            div()
                .absolute()
                .left(px(x - 2.))
                .w(px(4.))
                .rounded(px(2.))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(color, 0.),
                    linear_color_stop(color.alpha(0.), 1.),
                )),
        )
        .with_animation(id("flame", i), cycle(2.), move |d, t| streak(t, d))
    });

    let rocket_side = 56.;
    stage(look, w, h)
        .children(stars)
        .child(halo("launch", look, cx, cy, 130., 2.))
        .children(flames)
        .child(
            centred(div(), cx, cy, rocket_side, rocket_side)
                .child(
                    Icon::new(IconName::Rocket)
                        .size(px(rocket_side))
                        .text_color(accent)
                        // Lucide's rocket points up and to the right.
                        .transform(Transformation::rotate(radians(-PI / 4.))),
                )
                .with_animation("rocket", cycle(2.), move |d, t| {
                    d.top(px(cy - rocket_side / 2. + 5. * (t * TAU).sin()))
                }),
        )
        .into_any_element()
}

// ----- Small pieces -----------------------------------------------------------

/// A step's heading icon: a tile with a breathing glow and a gentle bob.
pub(super) fn heading_icon(key: &str, look: &Look, icon: IconName) -> AnyElement {
    let side = 44.;
    div()
        .relative()
        .flex_none()
        .size(px(side + 20.))
        .child(halo(
            key,
            look,
            (side + 20.) / 2.,
            (side + 20.) / 2.,
            side + 18.,
            3.,
        ))
        .child(
            centred(
                tile(look, icon, side, 22.),
                (side + 20.) / 2.,
                (side + 20.) / 2.,
                side,
                side,
            )
            .with_animation(
                SharedString::from(format!("{key}-bob")),
                cycle(3.),
                move |d, t| d.top(px(10. - 2.5 * (t * TAU).sin())),
            ),
        )
        .into_any_element()
}

/// A check mark that pops in once.
pub(super) fn pop_check(key: ElementId, color: Hsla, side: f32) -> impl IntoElement {
    Icon::new(IconName::Check)
        .size(px(side))
        .text_color(color)
        .with_animation(key, once(380), |icon, t| {
            // Overshoot slightly, then settle.
            let s = 0.3 + 0.7 * t + 0.18 * (t * PI).sin();
            icon.transform(Transformation::scale(size(s, s)))
        })
}

/// A ring that keeps pulsing out of the current step's marker.
pub(super) fn step_pulse(key: &str, color: Hsla, side: f32) -> impl IntoElement {
    ripple(key, color, side / 2., side / 2., side, side + 16., 1.8, 0.)
}

/// Fades and lifts `child` in when it first appears. `key` restarts it.
pub(super) fn enter(key: ElementId, child: impl IntoElement) -> impl IntoElement {
    div()
        .relative()
        .w_full()
        .child(child)
        .with_animation(key, once(420), |d, t| d.top(px(16. * (1. - t))).opacity(t))
}

/// A small status dot that breathes while something is being checked.
pub(super) fn busy_dot(key: ElementId, color: Hsla) -> impl IntoElement {
    div()
        .size(px(8.))
        .rounded_full()
        .bg(color)
        .with_animation(key, cycle(1.2), move |d, t| {
            d.bg(color.alpha(0.35 + 0.65 * wave(t)))
        })
}

/// Point used by tests: the pulse rests on every stop.
#[cfg(test)]
pub(super) fn pulse_stops() -> [f32; 4] {
    let span = PIPE_SPAN;
    [
        pulse_x(0.),
        pulse_x(1. / span),
        pulse_x(2. / span),
        pulse_x(3.2 / span),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pulse_rests_on_each_stop_in_order() {
        assert_eq!(pulse_stops(), PIPE_X);
        let mut last = 0.;
        for i in 0..100 {
            let x = pulse_x(i as f32 / 100.);
            assert!(x >= last, "pulse moved backwards at {i}");
            last = x;
        }
    }

    #[test]
    fn the_hammer_rises_strikes_and_returns() {
        assert_eq!(hammer_angle(0.), 0.);
        assert!(hammer_angle(0.5) < -0.5);
        assert!(hammer_angle(STRIKE) > 0.2);
        assert!(hammer_angle(0.999).abs() < 0.01);
    }

    #[test]
    fn each_account_unlocks_once_per_loop_and_the_still_frame_shows_one() {
        assert!(!unlocked(0, 0.) && unlocked(1, 0.));
        assert!(unlocked(0, 0.5) && !unlocked(1, 0.6));
        let (_, _, alpha) = key_flight(0.2, (0., 0.), (10., 0.), (10., 10.));
        assert_eq!(alpha, 1.);
        let (_, _, faded) = key_flight(0.49, (0., 0.), (10., 0.), (10., 10.));
        assert!(faded < 0.2);
    }

    #[test]
    fn easing_stays_in_range() {
        for i in 0..=10 {
            let t = i as f32 / 10.;
            assert!((0. ..=1.).contains(&ease_out(t)));
            assert!((0. ..=1.).contains(&smooth(t)));
            assert!((0. ..=1.).contains(&wave(t)));
        }
    }
}
