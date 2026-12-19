//! What has changed: in the copy of an agent, or in the project since the
//! last commit.

use super::screen::{clean, span, Ink, Row};
use super::view;
use crate::workspace::git;
use std::path::Path;

/// The state of the project according to Git.
#[derive(Default)]
pub struct Changes {
    pub files: usize,
    pub branch: String,
    pub rows: Vec<Row>,
    /// Positions of the file names in `rows`.
    titles: Vec<usize>,
}

impl Changes {
    /// With a diff, shows what the open task has changed, otherwise what has
    /// changed in the project since the last commit.
    pub async fn load(root: &Path, diff: Option<String>) -> Self {
        let branch = git(root, &["branch", "--show-current"]).await;
        if let Some(diff) = diff {
            let mut changes = Changes {
                branch: clean(branch.unwrap_or_default().trim()),
                ..Changes::default()
            };
            changes.add_diff(&diff);
            changes.add_overview(match changes.files {
                0 => " Die Aufgabe hat noch nichts geändert.".into(),
                1 => " Noch nicht im Projekt: 1 Datei".into(),
                n => format!(" Noch nicht im Projekt: {n} Dateien"),
            });
            return changes;
        }
        let Some(branch) = branch else {
            let text = " Kein Git-Repository. Mit `git init` werden Änderungen hier sichtbar.";
            return Changes {
                rows: vec![vec![span(text, Ink::Warn)]],
                ..Changes::default()
            };
        };
        let args = ["diff", "--no-color", "--no-ext-diff", "--relative"];
        let diff = match git(root, &[&args[..], &["HEAD"]].concat()).await {
            Some(diff) => diff,
            // Without a first commit there is no HEAD.
            None => git(root, &args).await.unwrap_or_default(),
        };
        let mut changes = Changes {
            branch: clean(branch.trim()),
            ..Changes::default()
        };
        changes.add_diff(&diff);
        let new = git(root, &["ls-files", "--others", "--exclude-standard"]).await;
        // Without a .gitignore, a build can leave thousands of new files.
        for (i, name) in new.unwrap_or_default().lines().enumerate() {
            let content = match i < MAX_NEW_FILES {
                true => new_file(&root.join(name)),
                false => Err(""),
            };
            changes.add_new(name, content);
        }
        match changes.files {
            0 => changes.add_overview(" Keine Änderungen seit dem letzten Commit.".into()),
            1 => {}
            n => changes.add_overview(format!(" {n} Dateien geändert")),
        }
        changes
    }

    /// Puts a list of all files in front of what changed in them.
    fn add_overview(&mut self, title: String) {
        let mut rows = vec![vec![span(title, Ink::Text).bold()]];
        for title in &self.titles {
            let mut row = self.rows[*title].clone();
            row.insert(0, span("  ", Ink::Text));
            rows.push(row);
        }
        rows.push(Row::new());
        // The names have moved down by what now stands above them.
        for title in &mut self.titles {
            *title += rows.len();
        }
        rows.append(&mut self.rows);
        self.rows = rows;
    }

    /// The name of each changed file with its figures.
    pub fn overview(&self) -> impl Iterator<Item = &Row> {
        self.titles.iter().filter_map(|title| self.rows.get(*title))
    }

    fn add_file(&mut self, name: &str) -> usize {
        if self.files > 0 {
            self.rows.push(Row::new());
        }
        self.files += 1;
        self.rows
            .push(vec![span(format!(" {}", clean(name)), Ink::Accent).bold()]);
        self.titles.push(self.rows.len() - 1);
        self.rows.len() - 1
    }

    fn add_line(&mut self, line: &str, ink: Ink) {
        self.rows
            .push(vec![span(format!("   {}", clean(line)), ink)]);
    }

    fn add_counts(&mut self, title: usize, added: usize, removed: usize) {
        if let Some(row) = self.rows.get_mut(title) {
            row.extend(view::counts(added, removed));
        }
    }

    pub fn add_diff(&mut self, diff: &str) {
        let (mut title, mut added, mut removed, mut head) = (0, 0, 0, true);
        for line in diff.lines() {
            if let Some(names) = line.strip_prefix("diff --git ") {
                self.add_counts(title, added, removed);
                (added, removed, head) = (0, 0, true);
                title = self.add_file(names.rsplit_once(" b/").map_or(names, |(_, name)| name));
            } else if line.starts_with("@@") {
                head = false;
                self.add_line(line, Ink::Dim);
            } else if head {
                let word = match line.split(' ').next() {
                    Some("new") => ("  neu", Ink::Good),
                    Some("deleted") => ("  gelöscht", Ink::Bad),
                    Some("Binary") => ("  binär", Ink::Dim),
                    _ => continue,
                };
                self.rows[title].push(span(word.0, word.1));
            } else if line.starts_with('+') {
                added += 1;
                self.add_line(line, Ink::Good);
            } else if line.starts_with('-') {
                removed += 1;
                self.add_line(line, Ink::Bad);
            } else {
                self.add_line(line, Ink::Text);
            }
        }
        self.add_counts(title, added, removed);
    }

    fn add_new(&mut self, name: &str, content: std::result::Result<String, &'static str>) {
        let title = self.add_file(name);
        self.rows[title].push(span("  neu", Ink::Good));
        let content = match content {
            Ok(content) => content,
            Err(why) => {
                self.rows[title].push(span(why, Ink::Dim));
                return;
            }
        };
        self.add_counts(title, content.lines().count(), 0);
        for line in content.lines().take(200) {
            self.add_line(&format!("+{line}"), Ink::Good);
        }
    }
}

/// New files above this size are listed without their content.
const MAX_NEW_FILE: u64 = 1_000_000;
/// New files after these are listed without their content.
const MAX_NEW_FILES: usize = 50;

/// The text of a new file, or the reason it is not shown. Large files are
/// not even opened: a model or data set may lie in the project.
fn new_file(path: &Path) -> std::result::Result<String, &'static str> {
    if path.metadata().is_ok_and(|m| m.len() > MAX_NEW_FILE) {
        return Err("  groß");
    }
    std::fs::read_to_string(path).map_err(|_| "  binär")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::screen;

    #[tokio::test]
    async fn changes_come_from_git() {
        let root = crate::tools::temp_project("changes");
        assert_eq!(Changes::load(&root, None).await.files, 0);
        std::fs::write(root.join("a.txt"), "eins\nzwei\n").unwrap();
        git(&root, &["init", "-q"]).await.unwrap();
        git(&root, &["add", "."]).await.unwrap();
        let commit = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "x",
        ];
        git(&root, &commit).await.unwrap();
        std::fs::write(root.join("a.txt"), "eins\ndrei\n").unwrap();
        std::fs::write(root.join("neu.txt"), "da\n").unwrap();
        let changes = Changes::load(&root, None).await;
        assert_eq!(changes.files, 2);
        let text: Vec<String> = changes.rows.iter().map(|r| screen::plain(r)).collect();
        assert_eq!(text[0], " 2 Dateien geändert");
        assert_eq!(text[1..4], ["   a.txt  +1  −1", "   neu.txt  neu  +1", ""]);
        assert_eq!(text[4], " a.txt  +1  −1");
        assert!(text.contains(&"   -zwei".to_string()) && text.contains(&"   +drei".to_string()));
        assert!(text.contains(&" neu.txt  neu  +1".to_string()));
    }
}
