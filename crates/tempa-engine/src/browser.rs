//! Choices for the browser pane.

/// Page zoom steps in percent.
pub const BROWSER_ZOOM_LEVELS: [u16; 17] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];

/// The next zoom step above or below `current`, stopping at the ends.
pub fn step_zoom(current: u16, zoom_in: bool) -> u16 {
    let mut levels = BROWSER_ZOOM_LEVELS.into_iter();
    let next = if zoom_in {
        levels.find(|&level| level > current)
    } else {
        levels.rfind(|&level| level < current)
    };
    next.unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_moves_one_step_and_stops_at_the_ends() {
        assert_eq!(step_zoom(100, true), 110);
        assert_eq!(step_zoom(100, false), 90);
        assert_eq!(step_zoom(105, false), 100);
        assert_eq!(step_zoom(500, true), 500);
        assert_eq!(step_zoom(25, false), 25);
    }
}
