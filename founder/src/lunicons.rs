//! The Lunicons library the folder icon picker offers, read from the app bundle.

use std::path::PathBuf;
use std::sync::LazyLock;

use objc2_foundation::NSBundle;

/// Folder name and menu title of each style; every style has the same icons.
pub(crate) const STYLES: [(&str, &str); 3] =
    [("two-tone", "Two-Tone"), ("outline", "Outline"), ("solid", "Solid")];

pub(crate) struct Category {
    pub(crate) dir: String,
    pub(crate) title: String,
    pub(crate) icons: Vec<String>,
}

/// `Contents/Resources/lunicons` in the app, the source copy under `cargo run`.
fn root() -> PathBuf {
    let bundled = NSBundle::mainBundle()
        .resourcePath()
        .map(|resources| PathBuf::from(resources.to_string()).join("lunicons"));
    match bundled {
        Some(path) if path.is_dir() => path,
        _ => PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/lunicons")),
    }
}

/// "files-and-folders" reads "Files & Folders".
fn title(dir: &str) -> String {
    let word = |word: &str| {
        let mut chars = word.chars();
        chars.next().map_or(String::new(), |first| first.to_uppercase().chain(chars).collect())
    };
    dir.split("-and-")
        .map(|part| part.split('-').map(word).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" & ")
}

static CATEGORIES: LazyLock<Vec<Category>> = LazyLock::new(|| {
    let names = |path: PathBuf| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        names
    };
    let style = root().join(STYLES[0].0);
    names(style.clone())
        .into_iter()
        .map(|dir| Category {
            title: title(&dir),
            icons: names(style.join(&dir))
                .into_iter()
                .filter_map(|file| file.strip_suffix(".svg").map(str::to_owned))
                .collect(),
            dir,
        })
        .collect()
});

pub(crate) fn categories() -> &'static [Category] {
    &CATEGORIES
}

/// Icons whose name holds every typed word, as (category index, icon name), at most `limit`.
pub(crate) fn search(text: &str, limit: usize) -> Vec<(usize, String)> {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(usize, String)> = categories()
        .iter()
        .enumerate()
        .flat_map(|(at, category)| category.icons.iter().map(move |name| (at, name)))
        .filter(|(_, name)| words.iter().all(|word| name.contains(word.as_str())))
        .map(|(at, name)| (at, name.clone()))
        .collect();
    // Exact and leading matches first: "cat" should show the cat before "category".
    let first = &words[0];
    found.sort_by_key(|(_, name)| (name != first, !name.starts_with(first.as_str()), name.len()));
    found.truncate(limit);
    found
}

pub(crate) fn svg(style: usize, category: usize, name: &str) -> Option<String> {
    let dir = &categories().get(category)?.dir;
    let style = STYLES.get(style)?.0;
    std::fs::read_to_string(root().join(style).join(dir).join(format!("{name}.svg"))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_is_every_category_in_every_style() {
        assert_eq!(categories().len(), 30);
        let folders = categories().iter().position(|c| c.dir == "files-and-folders").unwrap();
        assert_eq!(categories()[folders].title, "Files & Folders");
        assert_eq!(title("home-and-smart-home"), "Home & Smart Home");
        assert_eq!(title("weather"), "Weather");
        assert!(categories()[folders].icons.iter().any(|name| name == "folder"));
        for style in 0..STYLES.len() {
            let markup = svg(style, folders, "folder").expect("each style has it");
            assert!(markup.starts_with("<svg"));
        }
    }

    #[test]
    fn search_puts_the_exact_name_first() {
        let found = search("cat", 50);
        assert_eq!(found[0].1, "cat");
        assert!(found.iter().all(|(_, name)| name.contains("cat")));
        assert!(search("folder plus", 50).iter().any(|(_, name)| name == "folder-plus"));
        assert!(search("  ", 50).is_empty());
        assert_eq!(search("a", 7).len(), 7);
    }
}
