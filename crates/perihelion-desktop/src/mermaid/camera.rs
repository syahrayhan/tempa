pub(super) const MAX: f32 = 4.;
pub(super) const MIN: f32 = 0.025;
#[derive(Clone, Copy, Default)]
pub(super) struct Camera {
    pub(super) zoom: Option<f32>,
    pub(super) x: f32,
    pub(super) y: f32,
}
#[derive(Clone, Copy)]
pub(super) struct Geometry {
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) sx: f32,
    pub(super) sy: f32,
}
impl Geometry {
    pub(super) fn fit(self) -> f32 {
        (self.w / self.sx).min(self.h / self.sy).min(1.)
    }
    pub(super) fn scale(self, c: Camera) -> f32 {
        c.zoom.unwrap_or_else(|| self.fit())
    }
    pub(super) fn clamp(self, c: &mut Camera) {
        if c.zoom.is_none() {
            c.x = 0.;
            c.y = 0.;
            return;
        }
        let z = self.scale(*c);
        c.x = c.x.clamp(0., (self.sx * z - self.w).max(0.));
        c.y = c.y.clamp(0., (self.sy * z - self.h).max(0.));
    }
    pub(super) fn change(self, c: &mut Camera, value: Option<f32>) {
        let old = self.scale(*c);
        c.zoom = value.map(|v| v.clamp(MIN, MAX));
        let z = self.scale(*c);
        c.x = (c.x + self.w.min(self.sx * old) / 2.) / old * z - self.w / 2.;
        c.y = (c.y + self.h.min(self.sy * old) / 2.) / old * z - self.h / 2.;
        self.clamp(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_and_pan_reach_far_labels_on_long_and_wide_diagrams() {
        for (sx, sy) in [(3500., 180.), (190., 3900.), (2400., 1800.)] {
            let mut g = Geometry {
                w: 360.,
                h: 230.,
                sx,
                sy,
            };
            let mut c = Camera::default();
            assert!(sx * g.fit() <= g.w + 0.01 && sy * g.fit() <= g.h + 0.01);
            g.change(&mut c, Some(1.));
            c.x = sx;
            c.y = sy;
            g.clamp(&mut c);
            assert_eq!((c.x, c.y), ((sx - g.w).max(0.), (sy - g.h).max(0.)));
            g.change(&mut c, None);
            assert_eq!((c.x, c.y), (0., 0.));
            let old = g.scale(c);
            g.w *= 0.5;
            g.h *= 0.5;
            assert!(g.scale(c) < old);
            g.change(&mut c, Some(200.));
            assert_eq!(g.scale(c), MAX);
        }
    }
}
