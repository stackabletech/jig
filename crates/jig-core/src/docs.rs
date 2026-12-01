//! `jig docs`: the reference and the operations page, compiled in so they match the binary.

use std::fmt::Write as _;

pub const PAGES: [Page; 2] = [
    Page {
        name: "reference",
        file: "docs/reference.md",
        text: include_str!("../../../docs/reference.md"),
    },
    Page {
        name: "operations",
        file: "docs/operations.md",
        text: include_str!("../../../docs/operations.md"),
    },
];

#[derive(Debug, Clone, Copy)]
pub struct Page {
    /// What `jig docs <name>` takes to print the whole page.
    pub name: &'static str,
    pub file: &'static str,
    pub text: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section<'a> {
    /// 1 for `#`, 2 for `##`, and so on.
    pub level: usize,
    pub title: &'a str,
    /// The titles of the headings it sits under, outermost first, without the page's `#` title.
    pub parents: Vec<&'a str>,
    /// Byte offset of the heading line in the page.
    pub start: usize,
    /// The heading line and everything up to the next heading of the same or a higher level.
    pub text: &'a str,
}

/// Every section of a Markdown page, in order. A `#` line inside a fenced code block is not a
/// heading, since the pages' YAML and shell examples are full of comments.
pub fn sections(page: &str) -> Vec<Section<'_>> {
    let mut headings: Vec<(usize, usize, &str)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut offset = 0;
    for line in page.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        if let Some(c) = marker {
            let run = trimmed.chars().take_while(|x| *x == c).count();
            if run >= 3 {
                match fence {
                    None => fence = Some((c, run)),
                    Some((open, len))
                        if open == c && run >= len && trimmed[run..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    Some(_) => {}
                }
                continue;
            }
        }
        if fence.is_some() {
            continue;
        }
        let level = line.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&level) && line[level..].starts_with(' ') {
            headings.push((start, level, line[level..].trim()));
        }
    }

    let mut sections = Vec::with_capacity(headings.len());
    for (i, &(start, level, title)) in headings.iter().enumerate() {
        let end = headings[i + 1..]
            .iter()
            .find(|(_, other, _)| *other <= level)
            .map_or(page.len(), |(next, _, _)| *next);
        let mut parents = Vec::new();
        let mut above = level;
        for &(_, other, parent) in headings[..i].iter().rev() {
            if other < above && other > 1 {
                parents.push(parent);
                above = other;
            }
        }
        parents.reverse();
        sections.push(Section {
            level,
            title,
            parents,
            start,
            text: page[start..end].trim_end(),
        });
    }
    sections
}

/// The page a name selects, ignoring case.
pub fn page(name: &str) -> Option<Page> {
    PAGES
        .into_iter()
        .find(|page| page.name.eq_ignore_ascii_case(name))
}

/// The sections of every page whose heading contains every word of `query`, in any order and
/// ignoring case. A query without words matches nothing. A match inside an
/// earlier match is left out, because the earlier one already prints it. A page's `#` title is not
/// searched: it would match the whole page, which [`page`] prints by name.
pub fn search(query: &str) -> Vec<(Page, Section<'static>)> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(Page, Section<'static>)> = Vec::new();
    for page in PAGES {
        let mut covered_until = 0;
        for section in sections(page.text) {
            let title = section.title.to_lowercase();
            if section.level == 1
                || section.start < covered_until
                || !words.iter().all(|word| title.contains(word.as_str()))
            {
                continue;
            }
            covered_until = section.start + section.text.len();
            found.push((page, section));
        }
    }
    found
}

/// Up to `limit` headings sharing the most words with `query`, for a search that found nothing.
/// Two words count as shared when one begins with the other or they begin with the same five
/// letters, so `upgrading tests` finds `Writing an upgrade test`.
pub fn closest(query: &str, limit: usize) -> Vec<(Page, Section<'static>)> {
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 2)
        .map(str::to_lowercase)
        .collect();
    let mut scored: Vec<(usize, Page, Section<'static>)> = PAGES
        .into_iter()
        .flat_map(|page| sections(page.text).into_iter().map(move |s| (page, s)))
        .filter(|(_, section)| section.level > 1)
        .filter_map(|(page, section)| {
            let title = section.title.to_lowercase();
            let title_words: Vec<&str> = title
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| word.len() > 2)
                .collect();
            let score = words
                .iter()
                .filter(|word| {
                    title_words
                        .iter()
                        .any(|title_word| similar(word, title_word))
                })
                .count();
            (score > 0).then_some((score, page, section))
        })
        .collect();
    scored.sort_by_key(|scored| std::cmp::Reverse(scored.0));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, page, section)| (page, section))
        .collect()
}

fn similar(a: &str, b: &str) -> bool {
    let shared = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    shared == a.chars().count().min(b.chars().count()) || shared >= 5
}

/// The `##` and `###` headings of every page, indented by level, with how to print one.
pub fn index() -> String {
    let mut out = String::from(
        "jig's documentation, as built into this binary.\n\n\
         jig docs <page>       print a whole page: reference or operations\n\
         jig docs <words>      print every section whose heading contains all <words>, in any order\n",
    );
    for page in PAGES {
        let _ = write!(out, "\n{} ({})\n", page.name, page.file);
        for section in sections(page.text) {
            if section.level == 2 || section.level == 3 {
                let indent = "  ".repeat(section.level - 1);
                let _ = writeln!(out, "{indent}{}", section.title);
            }
        }
    }
    out
}

/// Where a section sits, such as `reference > The scenario file > operators:`.
pub fn location(page: Page, section: &Section<'_>) -> String {
    let mut parts = vec![page.name];
    parts.extend(section.parents.iter().copied());
    parts.push(section.title);
    parts.join(" > ")
}
