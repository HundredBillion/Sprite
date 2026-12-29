#[cfg(all(target_os = "linux", feature = "svg-surfaces"))]
pub fn install(cx: &mut sprite_ui::App) {
    // A refusal costs only the reference faces; the system's own fonts still
    // draw the window, so say so and carry on.
    if let Err(error) = cx.text_system().add_fonts(vec![
        std::borrow::Cow::Borrowed(REGULAR),
        std::borrow::Cow::Borrowed(BOLD),
    ]) {
        eprintln!("sprite: reference fonts not installed: {error}");
    }
}

#[cfg(all(target_os = "linux", feature = "svg-surfaces"))]
const REGULAR: &[u8] = include_bytes!("../assets/fonts/AdwaitaSans-Regular.ttf");
#[cfg(all(target_os = "linux", feature = "svg-surfaces"))]
const BOLD: &[u8] = include_bytes!("../assets/fonts/AdwaitaSans-Bold.ttf");

#[cfg(test)]
#[cfg(all(target_os = "linux", feature = "svg-surfaces"))]
mod tests {
    use super::*;
    use resvg::usvg::fontdb::{Database, Family, Query, Weight};

    #[test]
    fn bundled_faces_select_distinct_regular_and_bold_weights() {
        let mut db = Database::new();
        db.load_font_data(REGULAR.to_vec());
        db.load_font_data(BOLD.to_vec());
        let families = [Family::Name("Adwaita Sans")];
        let regular = db.query(&Query {
            families: &families,
            weight: Weight::NORMAL,
            ..Query::default()
        });
        let bold = db.query(&Query {
            families: &families,
            weight: Weight::BOLD,
            ..Query::default()
        });
        assert_ne!(regular, bold);
        assert_eq!(db.face(regular.unwrap()).unwrap().weight, Weight::NORMAL);
        assert_eq!(db.face(bold.unwrap()).unwrap().weight, Weight::BOLD);
    }
}
