//! Where the window opens: its last size and position, as long as they still fit on a screen.

use serde::{Deserialize, Serialize};

pub const MIN: (f64, f64) = (1000.0, 640.0);

/// `window.json`, in logical pixels (the format of the 1.x versions).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    pub maximized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    pub width: f64,
    pub height: f64,
}

impl Default for Place {
    fn default() -> Self {
        Place {
            maximized: false,
            x: None,
            y: None,
            width: 1500.0,
            height: 950.0,
        }
    }
}

/// A screen, in its own logical pixels.
#[derive(Clone, Copy)]
pub struct Screen {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Place {
    /// The place to use on these screens (the main one first): never larger than the main screen, and centred when the
    /// screen it was on is gone.
    pub fn fitted(self, screens: &[Screen]) -> Place {
        let mut p = Place {
            width: self.width.max(MIN.0),
            height: self.height.max(MIN.1),
            ..self
        };
        if let Some(main) = screens.first() {
            p.width = p.width.min(main.width);
            p.height = p.height.min(main.height - 60.0);
        }
        let seen = |x: f64, y: f64, s: &Screen| {
            (s.x - 100.0..s.x + s.width - 100.0).contains(&x) && (s.y - 20.0..s.y + s.height - 100.0).contains(&y)
        };
        let kept = matches!((p.x, p.y), (Some(x), Some(y)) if screens.iter().any(|s| seen(x, y, s)));
        if !kept {
            (p.x, p.y) = (None, None);
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Screen = Screen {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };

    #[test]
    fn a_window_stays_on_a_screen() {
        let p = Place {
            x: Some(2000.0),
            y: Some(50.0),
            ..Default::default()
        };
        let second = Screen { x: 1920.0, ..MAIN };
        assert_eq!(p.fitted(&[MAIN, second]).x, Some(2000.0));
        assert_eq!(p.fitted(&[MAIN]).x, None); // the second screen was unplugged
        let small = Screen {
            width: 1366.0,
            height: 768.0,
            ..MAIN
        };
        let p = p.fitted(&[small]);
        assert_eq!((p.width, p.height), (1366.0, 708.0));
    }

    #[test]
    fn the_file_of_the_first_versions_is_read() {
        let p: Place =
            serde_json::from_str(r#"{"maximized": true, "x": 12, "y": 8, "width": 1600, "height": 900}"#).unwrap();
        assert!(p.maximized && p.x == Some(12.0) && p.width == 1600.0);
        assert_eq!(serde_json::from_str::<Place>("{}").unwrap(), Place::default());
    }
}
