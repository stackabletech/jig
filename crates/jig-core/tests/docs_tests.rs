use jig_core::docs::{self, PAGES};

const PAGE: &str = "\
# Title

Intro.

## First

```yaml
# a YAML comment, not a heading
key: value
```

### Nested

~~~text
````
## inside a fence of the other kind
````
~~~

````markdown
```
## inside a longer fence
```
````

Nested body.

## Second

Second body.
";

#[test]
fn a_hash_line_inside_a_fence_is_not_a_heading() {
    let titles: Vec<&str> = docs::sections(PAGE).iter().map(|s| s.title).collect();
    assert_eq!(titles, ["Title", "First", "Nested", "Second"]);
}

#[test]
fn a_section_runs_to_the_next_heading_of_its_level_or_higher() {
    let sections = docs::sections(PAGE);
    let first = &sections[1];
    assert!(first.text.starts_with("## First"));
    assert!(first.text.contains("Nested body."), "{}", first.text);
    assert!(!first.text.contains("Second"), "{}", first.text);

    let nested = &sections[2];
    assert!(nested.text.ends_with("Nested body."), "{}", nested.text);
    assert_eq!(nested.parents, ["First"]);
    assert!(sections[3].parents.is_empty());
}

#[test]
fn a_heading_search_finds_the_section_on_the_real_pages() {
    let found = docs::search("UPGRADE TEST");
    assert_eq!(found.len(), 1, "{found:?}");
    let (page, section) = &found[0];
    assert_eq!(page.name, "reference");
    assert!(section.text.starts_with("## Writing an upgrade test"));
    assert!(
        !section.text[2..].contains("\n## "),
        "runs into the next section"
    );
}

#[test]
fn a_match_inside_an_earlier_match_is_printed_once() {
    let found = docs::search("case");
    let exclusive = found
        .iter()
        .find(|(_, section)| section.title == "An exclusive case")
        .expect("operations has an `An exclusive case` section");
    assert!(
        exclusive
            .1
            .text
            .contains("A failed case that installed operators")
    );
    assert!(
        !found
            .iter()
            .any(|(_, section)| section.title == "A failed case that installed operators"),
        "the nested section is printed twice"
    );
}

#[test]
fn the_page_title_is_not_searched() {
    assert!(
        docs::search("language reference").is_empty(),
        "a search printed the whole page"
    );
}

#[test]
fn the_closest_headings_share_a_word_with_the_query() {
    assert!(docs::search("upgrading tests").is_empty());
    let closest = docs::closest("upgrade tests nowhere", 5);
    assert!(
        closest
            .iter()
            .any(|(_, section)| section.title == "Writing an upgrade test"),
        "{closest:?}"
    );
    assert!(docs::closest("zzz qqq", 5).is_empty());
}

#[test]
fn the_index_lists_both_pages_down_to_level_three() {
    let index = docs::index();
    for page in PAGES {
        assert!(index.contains(page.file), "{index}");
    }
    assert!(index.contains("\n  Writing an upgrade test\n"), "{index}");
    assert!(index.contains("\n    `consts:`\n"), "{index}");
    assert!(
        !index.contains("Polled. The label is stripped"),
        "a fenced comment: {index}"
    );
    let deepest = docs::sections(PAGES[0].text)
        .into_iter()
        .find(|section| section.level == 4)
        .expect("the reference has a level-4 heading");
    assert!(!index.contains(deepest.title), "{index}");
}

#[test]
fn a_location_names_the_page_and_the_headings_above() {
    let found = docs::search("A failed case that installed operators");
    let (page, section) = &found[0];
    assert_eq!(
        docs::location(*page, section),
        "operations > An exclusive case > A failed case that installed operators"
    );
}

#[test]
fn every_word_has_to_occur_in_the_heading_in_any_order() {
    let found = docs::search("  test   UPGRADE ");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1.title, "Writing an upgrade test");
    assert!(docs::search("upgrade nowhere").is_empty());
}

#[test]
fn a_query_without_words_matches_nothing() {
    assert!(docs::search(" \t ").is_empty());
}
