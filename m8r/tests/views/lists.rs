//! The lists. A list is a table, and on a narrow screen each of its rows is a card (see the
//! rule in `assets/static/m8r.css`). A card has no head over it, so a cell whose value
//! doesn't say what it is has its column's name, in `data-label`.

use std::{fs, path::Path};

const VIEWS: &str = "assets/views";

/// Each table of the templates, in a page's order, with the columns that its cards name.
/// `None`: the table is no list, because its rows have headings of their own.
const TABLES: [(&str, Option<&[&str]>); 15] = [
    ("agent_sessions/index.html", Some(&["Agent", "Repo"])),
    ("agent_task_runs/index.html", Some(&[])),
    ("agent_tasks/form.html", Some(&[])),
    (
        "agent_tasks/index.html",
        Some(&["Enabled", "Category", "Agent and repos", "Schedule"]),
    ),
    ("agents/form.html", Some(&[])),
    (
        "agents/index.html",
        Some(&["Tool", "Model", "Effort", "Tasks"]),
    ),
    (
        "connections/index.html",
        Some(&["Scope", "Created at", "Last used at"]),
    ),
    ("errors/index.html", Some(&["Created at", "Cleared at"])),
    ("git_items/index.html", Some(&[])),
    ("oauth/authorize.html", None),
    ("passkeys/index.html", Some(&["Created at", "Last used at"])),
    (
        "passkeys/index.html",
        Some(&["Created at", "Last used at", "Expires at"]),
    ),
    ("repos/index.html", Some(&["Git items", "Tasks"])),
    ("terminals/index.html", Some(&["Status", "Created at"])),
    ("tools/index.html", None),
];

/// The templates under `folder`, as `TABLES` names them.
fn templates(folder: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            templates(&path, found);
        } else {
            let name = path.strip_prefix(VIEWS).unwrap();
            found.push(name.to_str().unwrap().to_string());
        }
    }
}

/// The tables of `TABLES`, each with its line there: all of a table, from its opening tag to
/// its closing tag.
fn tables() -> Vec<(&'static str, Option<&'static [&'static str]>, String)> {
    let mut found = Vec::new();
    templates(Path::new(VIEWS), &mut found);
    found.sort();
    let mut tables = Vec::new();
    for name in found {
        let page = fs::read_to_string(Path::new(VIEWS).join(&name)).unwrap();
        for rest in page.split("<table").skip(1) {
            let table = rest.split_once("</table>").unwrap().0;
            tables.push((name.clone(), table.to_string()));
        }
    }
    // A new table gets a line in `TABLES`, which says what its cards name.
    let names: Vec<&str> = tables.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, TABLES.map(|(name, _)| name));
    let lines = TABLES.into_iter().zip(tables);
    lines
        .map(|((name, labels), (_, table))| (name, labels, table))
        .collect()
}

/// The opening tags of `tag` in `html`: what each has between its name and its `>`.
fn tags<'a>(html: &'a str, tag: &str) -> Vec<&'a str> {
    html.split(&format!("<{tag}"))
        .skip(1)
        .filter(|rest| rest.starts_with([' ', '>']))
        .map(|rest| rest.split_once('>').unwrap().0)
        .collect()
}

/// The value of an attribute of an opening tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = tag.split_once(&format!(" {name}=\""))?;
    Some(rest.split_once('"').unwrap().0)
}

#[test]
fn every_table_of_the_pages_is_a_list_or_has_row_headings() {
    let styles = fs::read_to_string("assets/static/m8r.css").unwrap();
    for (name, labels, table) in tables() {
        let row_headings = tags(&table, "th")
            .iter()
            .filter(|th| attribute(th, "scope") == Some("row"))
            .count();
        if labels.is_some() {
            assert_eq!(row_headings, 0, "{name}");
        } else {
            // A table of names and values stays a table on every screen: each row starts
            // with its heading, and no cell needs another name.
            assert_eq!(row_headings, tags(&table, "tr").len(), "{name}");
            assert!(!table.contains("data-label"), "{name}");
        }
        // A table has no class that the stylesheet doesn't know.
        let opening = table.split_once('>').unwrap().0;
        for class in attribute(opening, "class")
            .iter()
            .flat_map(|all| all.split(' '))
        {
            assert!(styles.contains(&format!(".{class} ")), "{name}: {class}");
        }
    }
}

#[test]
fn a_card_names_the_columns_whose_values_need_it() {
    for (name, labels, table) in tables() {
        let Some(labels) = labels else { continue };
        // The head row, and the row that the template writes for each item.
        let mut rows = table.split("<tr").skip(1);
        let heads: Vec<&str> = if table.contains("<th") {
            let head = rows.next().unwrap();
            let names = head.split("</th>").filter_map(|th| th.split_once("<th"));
            names.map(|(_, th)| th.split_once('>').unwrap().1).collect()
        } else {
            Vec::new()
        };
        let row = rows.find(|row| !row.contains("colspan")).unwrap();
        let cells = tags(row, "td");
        if !heads.is_empty() {
            assert_eq!(cells.len(), heads.len(), "{name}");
        }
        // A name is the column's: what the card says is what the head says.
        let mut named = Vec::new();
        for (at, cell) in cells.iter().enumerate() {
            if let Some(label) = attribute(cell, "data-label") {
                assert_eq!(label, heads[at], "{name}");
                named.push(label);
            }
        }
        assert_eq!(named, labels, "{name}");
    }
}
