//! How far into a picture the viewer looks (T3 Code's `ZoomableImage.tsx`, MIT):
//! the picture is fitted, then zoomed up to eight times and scrolled.

pub(super) const MAX_ZOOM: f32 = 8.;

/// The zoom and the scroll position, in points from the picture's top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Camera {
    pub(super) zoom: f32,
    pub(super) x: f32,
    pub(super) y: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            zoom: 1.,
            x: 0.,
            y: 0.,
        }
    }
}

/// A fitted picture and the room it may fill, each as width and height.
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    pub(super) fitted: (f32, f32),
    pub(super) room: (f32, f32),
}

impl Frame {
    /// The scale that fits `natural` into `room`, never enlarging it.
    pub(super) fn new(natural: (f32, f32), room: (f32, f32)) -> Self {
        let fit = (room.0 / natural.0).min(room.1 / natural.1).min(1.);
        Self {
            fitted: (natural.0 * fit, natural.1 * fit),
            room,
        }
    }

    pub(super) fn content(&self, zoom: f32) -> (f32, f32) {
        (self.fitted.0 * zoom, self.fitted.1 * zoom)
    }

    /// What shows of the picture: it grows with it until it fills the room.
    pub(super) fn view(&self, zoom: f32) -> (f32, f32) {
        let (width, height) = self.content(zoom);
        (width.min(self.room.0), height.min(self.room.1))
    }

    fn clamp(&self, camera: &mut Camera) {
        let (content, view) = (self.content(camera.zoom), self.view(camera.zoom));
        camera.x = camera.x.clamp(0., (content.0 - view.0).max(0.));
        camera.y = camera.y.clamp(0., (content.1 - view.1).max(0.));
    }

    /// Zooms to `next`, keeping the point at `from_center` of the view in place.
    /// False when nothing changed.
    pub(super) fn zoom(&self, camera: &mut Camera, next: f32, from_center: (f32, f32)) -> bool {
        let next = next.clamp(1., MAX_ZOOM);
        if next == camera.zoom {
            return false;
        }
        let view = self.view(camera.zoom);
        let anchor = (
            (camera.x + view.0 / 2. + from_center.0) / camera.zoom,
            (camera.y + view.1 / 2. + from_center.1) / camera.zoom,
        );
        camera.zoom = next;
        let view = self.view(next);
        camera.x = anchor.0 * next - (view.0 / 2. + from_center.0);
        camera.y = anchor.1 * next - (view.1 / 2. + from_center.1);
        self.clamp(camera);
        true
    }

    /// Scrolls by `by`; false when it could not move.
    pub(super) fn pan(&self, camera: &mut Camera, by: (f32, f32)) -> bool {
        let before = *camera;
        camera.x += by.0;
        camera.y += by.1;
        self.clamp(camera);
        *camera != before
    }

    /// Whether the picture is wider than the room, so arrows left and right
    /// scroll it instead of going to the next one.
    pub(super) fn scrolls_sideways(&self, camera: Camera) -> bool {
        self.content(camera.zoom).0 > self.view(camera.zoom).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fits_and_is_never_enlarged() {
        assert_eq!(
            Frame::new((2000., 1000.), (500., 500.)).fitted,
            (500., 250.)
        );
        assert_eq!(Frame::new((40., 20.), (500., 500.)).fitted, (40., 20.));
    }

    #[test]
    fn zooming_stays_in_range_and_keeps_the_point_under_the_pointer() {
        let frame = Frame::new((1000., 1000.), (400., 400.));
        let mut camera = Camera::default();
        assert!(frame.zoom(&mut camera, 2., (100., 0.)));
        // The point 300 from the left is at 600 of the doubled picture, still
        // 300 from the left of the view.
        assert_eq!((camera.zoom, camera.x, camera.y), (2., 300., 200.));
        assert!(frame.zoom(&mut camera, 100., (0., 0.)));
        assert_eq!(camera.zoom, MAX_ZOOM);
        assert!(!frame.zoom(&mut camera, 9., (0., 0.)));
        assert!(frame.zoom(&mut camera, 0.1, (0., 0.)));
        assert_eq!(camera, Camera::default());
    }

    #[test]
    fn panning_stops_at_the_edges() {
        let frame = Frame::new((1000., 500.), (400., 400.));
        let mut camera = Camera::default();
        assert!(!frame.pan(&mut camera, (40., 0.)));
        assert!(!frame.scrolls_sideways(camera));
        frame.zoom(&mut camera, 2., (-200., -100.));
        assert_eq!((camera.x, camera.y), (0., 0.));
        assert!(frame.scrolls_sideways(camera));
        assert!(frame.pan(&mut camera, (9999., 9999.)));
        assert_eq!((camera.x, camera.y), (400., 0.));
    }
}
