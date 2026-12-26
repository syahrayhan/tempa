use super::checks::{inline_local_images, viewport_height_unit};
use super::markup::visible_text;

#[test]
fn viewport_units_are_found_where_css_is_and_nowhere_else() {
    for page in [
        "<style>a{height:100vh}</style>",
        "<style>a{margin:14px/3svh}</style>",
        "<div style=\"height: calc(100dvh - 2px)\"></div>",
        "<style>a{width:+.5vmax}</style>",
        "<script>el.innerHTML = '<div style=\"height:50vh\">';</script>",
        "<style media=\"(width > 400px)\">a{height:1e2vb}</style>",
    ] {
        assert!(viewport_height_unit(page).is_some(), "{page}");
    }
    for page in [
        "<p>100vh is the unit</p>",
        "<style>/* 100vh */ a::after{content:'100vh'}</style>",
        "<style>a{background:url(data:image/png;base64,ab/1vh+)} .h-100vmax{}</style>",
        "<style>a{width:50vw;height:10vmin}</style>",
        "<img title=\"style=1vh\">",
        "<!-- <style>a{height:1vh}</style> -->",
    ] {
        assert_eq!(viewport_height_unit(page), None, "{page}");
    }
}

#[test]
fn visible_text_is_what_the_markup_shows() {
    let page = "<head><title>T</title></head><body><ul><li>one</li><li>two &lt;3</li></ul>\
        <style>x{}</style><!-- no --><table><tr><td>a</td><td>b</td></tr></table>";
    assert_eq!(visible_text(page, 100), "one\ntwo <3\na b");
    assert_eq!(visible_text("héllo wörld", 5), "héllo");
}

#[test]
fn local_images_are_copied_into_the_page() {
    let folder = tempfile::tempdir().unwrap();
    let dot = folder.path().join("dot.png");
    std::fs::write(&dot, b"\x89PNG\r\n\x1a\nfoobar").unwrap();
    let dot = dot.display();
    let page = format!(
        "<p>{dot} isn't \"one\"</p><img alt=\"{dot}\" src=\"{dot}\"><img src=\"//host/a.png\">\
         <style>a{{background:url({dot})}}</style><script>i.src = \"file://{dot}\";</script>"
    );
    let (done, missing) = inline_local_images(page.clone(), true).unwrap();
    assert!(missing.is_empty());
    assert_eq!(
        done.matches("data:image/png;base64,iVBORw0KGgpmb29iYXI=")
            .count(),
        3
    );
    // Words to read, and web addresses, stay as written.
    assert!(done.starts_with(&format!("<p>{dot} isn't")));
    assert!(done.contains(&format!("alt=\"{dot}\"")) && done.contains("//host/a.png"));
    assert!(
        inline_local_images(page, false)
            .unwrap_err()
            .contains("full-access")
    );
}

#[test]
fn a_preview_names_what_it_cannot_read_and_keeps_within_bounds() {
    let (page, missing) =
        inline_local_images("<img src=\"/no/such/dot.png\">".to_owned(), true).unwrap();
    assert_eq!(missing, ["/no/such/dot.png"]);
    assert!(page.contains("/no/such/dot.png"));
}
