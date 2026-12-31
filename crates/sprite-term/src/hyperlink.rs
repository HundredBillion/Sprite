use crate::CellPosition;
use libghostty_vt::Terminal;
/// Whether a hyperlink target may be offered to the application.
///
/// Compares the scheme case-insensitively and requires the `://` form, so a
/// value like `javascript:` or a bare path is refused rather than guessed at.
pub(crate) fn is_allowed_link(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return false;
    };
    if !rest.starts_with("//") {
        return false;
    }
    ALLOWED_LINK_SCHEMES
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
}

/// Schemes a hyperlink may use.
///
/// Deliberately tiny. `file:`, bare paths, and application schemes stay out
/// until someone trusts them explicitly: an escape sequence is untrusted input,
/// and opening a local path or a custom handler on its say-so is how a terminal
/// becomes an execution vector.
const ALLOWED_LINK_SCHEMES: [&str; 2] = ["https", "http"];

/// The allowed hyperlink target at a cell, if any.
///
/// Returns `None` for a cell with no link and for any target the scheme policy
/// refuses, so a caller cannot distinguish "no link" from "denied" and act on
/// the difference.
pub(crate) struct ResolvedHyperlink {
    pub(crate) uri: String,
    pub(crate) span: crate::HyperlinkSpan,
}

/// A visible URL wins over everything: what the person can read is where the
/// click goes. Failing that, an OSC 8 label is a link only when its address is
/// shown nowhere on the row — see `titled_link_at`.
///
/// A visible URL may run across rows, as a long link does when the terminal
/// or the application printing it wraps it, so the rows around the clicked one
/// are read as they are needed. See `wrapped_url_at`.
pub(crate) fn resolve_hyperlink(
    terminal: &Terminal<'_, '_>,
    position: CellPosition,
    frame: Option<&crate::RenderSnapshot>,
) -> Option<ResolvedHyperlink> {
    let columns = usize::from(terminal.cols().ok()?);
    let height = terminal.rows().ok()?;
    let mut lines = Lines::new(|row| {
        if let Some(line) = frame.and_then(|frame| frame.rows.get(usize::from(row))) {
            return Some(Line {
                cells: line
                    .cells
                    .iter()
                    .map(|cell| cell.text.as_str().chars().next().unwrap_or(' '))
                    .collect(),
                soft_wrapped: line.wrapped,
            });
        }
        (row < height)
            .then(|| read_line(terminal, row, columns))
            .flatten()
    });
    if let Some((uri, span)) = wrapped_url_at(&mut lines, position) {
        return Some(ResolvedHyperlink { uri, span });
    }
    let row = &lines.get(position.row)?.cells;
    let (uri, start, end) = titled_link_at(terminal, row, position)?;
    Some(ResolvedHyperlink {
        uri,
        span: crate::HyperlinkSpan::single(position.row, start as u16, end as u16),
    })
}

/// One visible row: its characters, and whether the terminal wrapped it onto
/// the next row because it ran out of columns.
struct Line {
    cells: Vec<char>,
    soft_wrapped: bool,
}

fn read_line(terminal: &Terminal<'_, '_>, row: u16, columns: usize) -> Option<Line> {
    use libghostty_vt::point::{Coordinate as PointCoordinate, Point};

    let mut cells = vec![' '; columns];
    let mut soft_wrapped = false;
    for (column, character) in cells.iter_mut().enumerate() {
        let cell = terminal
            .grid_ref(Point::Viewport(PointCoordinate {
                x: column as u16,
                y: u32::from(row),
            }))
            .ok()?;
        if column == 0 {
            soft_wrapped = cell
                .row()
                .and_then(|line| line.is_wrapped())
                .unwrap_or(false);
        }
        let mut graphemes = [' '; 8];
        if let Ok(count) = cell.graphemes(&mut graphemes)
            && let Some(first) = graphemes[..count].first()
        {
            *character = *first;
        }
    }
    Some(Line {
        cells,
        soft_wrapped,
    })
}

/// The visible rows, each read once and only when asked for.
struct Lines<F> {
    read: F,
    // Search up to seven rows above and below the clicked cell.
    read_rows: [Option<(u16, Option<Line>)>; 2 * MOST_ROWS as usize - 1],
}

impl<F: FnMut(u16) -> Option<Line>> Lines<F> {
    fn new(read: F) -> Self {
        Self {
            read,
            read_rows: std::array::from_fn(|_| None),
        }
    }

    fn get(&mut self, row: u16) -> Option<&Line> {
        let index = usize::from(row) % self.read_rows.len();
        let slot = &mut self.read_rows[index];
        if slot.as_ref().is_none_or(|(key, _)| *key != row) {
            *slot = Some((row, (self.read)(row)));
        }
        slot.as_ref()?.1.as_ref()
    }
}

/// The most rows one URL may run across.
const MOST_ROWS: u16 = 8;

/// How many blank cells may sit between a cut URL and the edge of the text.
/// An application that wraps its own text, as Claude Code does, can leave a
/// column of padding before the edge of its pane.
const EDGE_MARGIN: usize = 2;

/// The visible URL under a cell, joined across the rows it wraps onto.
///
/// A URL continues on the next row in two cases. The terminal wrapped the row
/// itself: the next row goes on from its first cell. Or an application broke
/// its own line, which the terminal cannot see: then the URL must run to the
/// edge of its text, within `EDGE_MARGIN` of the last column or of a pane
/// border, and the next row must go on at or before the column the URL began
/// in, as wrapped text does under its indent. A URL that merely ends at a line's
/// end, short of the edge, is never joined to the row below.
fn wrapped_url_at<F: FnMut(u16) -> Option<Line>>(
    lines: &mut Lines<F>,
    position: CellPosition,
) -> Option<(String, crate::HyperlinkSpan)> {
    let lowest = position.row.saturating_sub(MOST_ROWS - 1);
    let mut row = position.row;
    loop {
        // Release the row borrow before fetching continuation rows.
        let mut offset = 0;
        loop {
            let candidate = url_starts(&lines.get(row)?.cells[offset..]).next();
            let Some((start, end)) = candidate else { break };
            let (start, end) = (offset + start, offset + end);
            offset = end;
            if row == position.row {
                let column = usize::from(position.column);
                if start > column {
                    break;
                }
                if end <= column {
                    continue;
                }
            } else if !cut_at_edge(&lines.get(row)?.cells, end) {
                continue;
            }
            if let Some(link) = follow_url(lines, row, start, end)
                && link.1.contains(position)
            {
                return Some(link);
            }
        }
        // A URL that began higher up reaches this row only through the row
        // above it.
        if row == lowest || row == 0 || !lines.get(row - 1).is_some_and(reaches_edge) {
            return None;
        }
        row -= 1;
    }
}

/// One URL from where it starts, followed onto the rows it wraps onto.
fn follow_url<F: FnMut(u16) -> Option<Line>>(
    lines: &mut Lines<F>,
    row: u16,
    start: usize,
    end: usize,
) -> Option<(String, crate::HyperlinkSpan)> {
    let first = lines.get(row)?;
    let region_left = first.cells[..start]
        .iter()
        .rposition(|cell| is_border(*cell))
        .map_or(0, |border| border + 1);
    // (row, start, end) of each row's part of the URL.
    let mut parts = [(row, start, end); MOST_ROWS as usize];
    let mut count = 1;
    let mut uri = String::new();
    uri.extend(&first.cells[start..end]);
    let mut resume: Option<usize> = None;
    while count < parts.len() {
        let (at, _, part_end) = parts[count - 1];
        // Every row the URL is cut on is cut at the same column.
        if part_end != end {
            break;
        }
        let Some(line) = lines.get(at) else {
            break;
        };
        let soft = line.soft_wrapped && part_end == line.cells.len();
        if !soft && !cut_at_edge(&line.cells, part_end) {
            break;
        }
        let Some(next) = at.checked_add(1).and_then(|below| lines.get(below)) else {
            break;
        };
        let column = if soft {
            0
        } else {
            match next.cells[region_left..]
                .iter()
                .position(|cell| !cell.is_whitespace())
            {
                Some(offset) => region_left + offset,
                None => break,
            }
        };
        let fits = match resume {
            None => soft || column <= start,
            Some(earlier) => column == earlier,
        };
        if !fits
            || !next
                .cells
                .get(column)
                .is_some_and(|cell| is_url_cell(*cell))
        {
            break;
        }
        let mut part_end = column;
        while part_end < next.cells.len() && is_url_cell(next.cells[part_end]) {
            part_end += 1;
        }
        let continuation = &next.cells[column..part_end];
        if !soft && !application_wrap(&uri, continuation, &next.cells[part_end..]) {
            break;
        }
        resume = Some(column);
        parts[count] = (at + 1, column, part_end);
        count += 1;
        uri.extend(continuation);
    }
    let mut removed = trim_sentence(&mut uri);
    let parts = &parts[..count];
    let mut last = count - 1;
    while removed >= parts[last].2 - parts[last].1 {
        removed -= parts[last].2 - parts[last].1;
        last = last.checked_sub(1)?;
    }
    let last_end = parts[last].2 - removed;
    if !is_allowed_link(&uri) {
        return None;
    }
    let span = if last == 0 {
        crate::HyperlinkSpan::single(row, start as u16, last_end as u16)
    } else {
        crate::HyperlinkSpan {
            row,
            start_column: start as u16,
            end_column: last_end as u16,
            rows: (last + 1) as u16,
            left_column: parts[1].1 as u16,
            right_column: end as u16,
        }
    };
    Some((uri, span))
}

/// An application break has no wrap marker. Require one token on the
/// continuation line within this pane. Never extend a complete host, even
/// when the next token looks like a path or contains user information.
fn application_wrap(uri: &str, continuation: &[char], rest: &[char]) -> bool {
    if rest
        .iter()
        .take_while(|c| !is_border(**c))
        .any(|c| !c.is_whitespace())
        || continuation.windows(3).any(|s| s == [':', '/', '/'])
    {
        return false;
    }
    let Some((_, address)) = uri.split_once("://") else {
        return false;
    };
    if address.contains(['/', '?', '#']) {
        return true;
    }

    // Allow a split like github.c + om/repo. A two-letter suffix
    // (including .co) can already be a complete domain.
    let Some((host, suffix)) = address.rsplit_once('.') else {
        return false;
    };
    let tail = continuation
        .split(|c| matches!(c, '/' | '?' | '#'))
        .next()
        .unwrap_or_default();
    !host.is_empty()
        && !host.contains(['@', ':', '\\'])
        && suffix.len() == 1
        && suffix.as_bytes()[0].is_ascii_alphabetic()
        && (1..=62).contains(&tail.len())
        && tail.iter().all(char::is_ascii_alphabetic)
}

/// Punctuation that ends a sentence rather than an address.
fn trim_sentence(uri: &mut String) -> usize {
    let original = uri.len();
    let mut pairs = [('(', ')', 0_i32), ('[', ']', 0), ('{', '}', 0)];
    if uri.contains([')', ']', '}']) {
        for c in uri.chars() {
            for (open, close, balance) in &mut pairs {
                *balance += i32::from(c == *open) - i32::from(c == *close);
            }
        }
    }
    while let Some(c) = uri.chars().next_back() {
        if let Some((_, _, balance)) = pairs.iter_mut().find(|(_, close, _)| *close == c) {
            if *balance >= 0 {
                break;
            }
            *balance += 1;
        } else if !".,!?;:>".contains(c) {
            break;
        }
        uri.pop();
    }
    original - uri.len()
}

/// Whether text running to `end` stops there because the row ran out: only
/// blanks, at most `EDGE_MARGIN` of them, lie between it and the last column
/// or a pane border.
fn cut_at_edge(cells: &[char], end: usize) -> bool {
    let mut edge = end;
    while edge < cells.len() && !is_border(cells[edge]) {
        if !cells[edge].is_whitespace() {
            return false;
        }
        edge += 1;
    }
    end > 0 && !cells[end - 1].is_whitespace() && edge - end <= EDGE_MARGIN
}

/// Whether any text on a row runs to an edge, so the row below may go on
/// with it.
fn reaches_edge(line: &Line) -> bool {
    let cells = &line.cells;
    let edges = cells
        .iter()
        .enumerate()
        .filter(|(_, cell)| is_border(**cell))
        .map(|(edge, _)| edge)
        .chain(std::iter::once(cells.len()));
    line.soft_wrapped
        || edges.into_iter().any(|edge| {
            let lowest = edge.saturating_sub(EDGE_MARGIN + 1);
            cells[lowest..edge]
                .iter()
                .rposition(|cell| !cell.is_whitespace())
                .is_some_and(|offset| cut_at_edge(cells, lowest + offset + 1))
        })
}

/// A cell a URL can be made of: not a blank, and not a pane border.
fn is_url_cell(cell: char) -> bool {
    !cell.is_whitespace() && !is_border(cell)
}

/// Box-drawing and block characters, which terminal multiplexers such as
/// herdr and tmux draw between panes.
fn is_border(cell: char) -> bool {
    matches!(cell, '\u{2500}'..='\u{259f}')
}

/// The OSC 8 target of a descriptive label, when the label is the only way to
/// reach it (issue #161).
///
/// Two refusals keep the label from misleading. Linked text that shows a URL
/// offers only that URL, so a label cannot display one address and open
/// another. And a label whose address is printed elsewhere on the row stays
/// plain text: the address is the link, and the label beside it is not a
/// second one (issue #96).
fn titled_link_at(
    terminal: &Terminal<'_, '_>,
    row: &[char],
    position: CellPosition,
) -> Option<(String, usize, usize)> {
    let column = usize::from(position.column);
    let target = osc8_target(terminal, position.row, column)?;
    if !is_allowed_link(&target) {
        return None;
    }
    let same_link = |column: usize| {
        osc8_target(terminal, position.row, column).is_some_and(|other| other == target)
    };
    let mut start = column;
    while start > 0 && same_link(start - 1) {
        start -= 1;
    }
    let mut end = column + 1;
    while end < row.len() && same_link(end) {
        end += 1;
    }
    let address_is_shown = visible_urls(row)
        .any(|(uri, url_start, url_end)| uri == target || (url_start < end && start < url_end));
    (!address_is_shown).then_some((target, start, end))
}

fn osc8_target(terminal: &Terminal<'_, '_>, row: u16, column: usize) -> Option<String> {
    use libghostty_vt::point::{Coordinate as PointCoordinate, Point};

    let cell = terminal
        .grid_ref(Point::Viewport(PointCoordinate {
            x: u16::try_from(column).ok()?,
            y: u32::from(row),
        }))
        .ok()?;
    let mut buffer = [0_u8; 2048];
    let written = cell.hyperlink_uri(&mut buffer).ok()?;
    if written == 0 {
        return None;
    }
    std::str::from_utf8(&buffer[..written])
        .ok()
        .map(str::to_owned)
}

#[cfg(test)]
fn url_at(row: &[char], column: usize) -> Option<(String, usize, usize)> {
    visible_urls(row).find(|(_, start, end)| *start <= column && column < *end)
}

/// Where each URL on a row starts, and where its cells end before closing
/// punctuation is taken off.
fn url_starts(row: &[char]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut offset = 0;
    std::iter::from_fn(move || {
        while offset < row.len() {
            let start = offset;
            offset += 1;
            if !matches!(row[start], 'h' | 'H') {
                continue;
            }
            let Some(scheme) = ALLOWED_LINK_SCHEMES.iter().find(|scheme| {
                row.get(start..start + scheme.len() + 3)
                    .is_some_and(|characters| {
                        characters
                            .iter()
                            .copied()
                            .map(|c| c.to_ascii_lowercase())
                            .eq(scheme.chars().chain("://".chars()))
                    })
            }) else {
                continue;
            };
            offset = start + scheme.len() + 3;
            while offset < row.len() && is_url_cell(row[offset]) {
                offset += 1;
            }
            return Some((start, offset));
        }
        None
    })
}

/// Every allowed URL printed on a row, with its cell span.
fn visible_urls(row: &[char]) -> impl Iterator<Item = (String, usize, usize)> + '_ {
    url_starts(row).filter_map(|(start, mut end)| {
        let mut uri: String = row[start..end].iter().collect();
        end -= trim_sentence(&mut uri);
        is_allowed_link(&uri).then_some((uri, start, end))
    })
}

#[cfg(test)]
mod hyperlink_tests {
    use super::url_at;

    #[test]
    fn resolves_visible_http_url_at_clicked_cell() {
        let row: Vec<char> = "open https://example.com/path now".chars().collect();
        assert_eq!(
            url_at(&row, 15),
            Some(("https://example.com/path".to_owned(), 5, 29))
        );
    }

    #[test]
    fn excludes_trailing_punctuation_and_non_http_schemes() {
        let row: Vec<char> = "https://example.com/path, ftp://example.com"
            .chars()
            .collect();
        assert_eq!(
            url_at(&row, 10).map(|(uri, _, _)| uri),
            Some("https://example.com/path".to_owned())
        );
        assert_eq!(url_at(&row, 30), None);
    }

    #[test]
    fn resolves_the_url_under_the_column_when_a_row_has_multiple_urls() {
        let row: Vec<char> = "https://one.example https://two.example/path"
            .chars()
            .collect();
        let column = "https://one.example ".chars().count();

        assert_eq!(
            url_at(&row, column).map(|(uri, _, _)| uri),
            Some("https://two.example/path".to_owned())
        );
    }
}

#[cfg(test)]
mod link_tests {
    use super::is_allowed_link;

    #[test]
    fn ordinary_web_links_are_allowed() {
        assert!(is_allowed_link("https://example.com/page"));
        assert!(is_allowed_link("http://example.com"));
        assert!(is_allowed_link("HTTPS://example.com"));
    }

    #[test]
    fn everything_else_is_refused() {
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>",
            "vscode://open",
            "/etc/passwd",
            "example.com",
            "",
            "https:/example.com",
            "https:example.com",
        ] {
            assert!(!is_allowed_link(refused), "{refused} must be refused");
        }
    }
}

#[cfg(test)]
mod wrapped_url_tests {
    use super::{Line, Lines, wrapped_url_at};
    use crate::{CellPosition, HyperlinkSpan};

    /// A screen `width` columns wide. A row ending in `\u{21b5}` was wrapped
    /// by the terminal; the mark itself is not drawn.
    fn screen(width: usize, rows: &[&str]) -> Vec<Line> {
        rows.iter()
            .map(|row| {
                let soft_wrapped = row.ends_with('\u{21b5}');
                let mut cells: Vec<char> = row.trim_end_matches('\u{21b5}').chars().collect();
                cells.resize(width, ' ');
                Line {
                    cells,
                    soft_wrapped,
                }
            })
            .collect()
    }

    fn link(lines: &[Line], row: u16, column: u16) -> Option<(String, HyperlinkSpan)> {
        let mut lines = Lines::new(|at: u16| {
            lines.get(usize::from(at)).map(|line| Line {
                cells: line.cells.clone(),
                soft_wrapped: line.soft_wrapped,
            })
        });
        wrapped_url_at(&mut lines, CellPosition { row, column })
    }

    fn uri(lines: &[Line], row: u16, column: u16) -> Option<String> {
        link(lines, row, column).map(|(uri, _)| uri)
    }

    #[test]
    fn hard_break_does_not_extend_a_hostname() {
        let lines = screen(19, &["https://example.org", "next command"]);
        assert_eq!(uri(&lines, 0, 3).as_deref(), Some("https://example.org"));
        assert_eq!(uri(&lines, 1, 1), None);
        let links = screen(19, &["https://example.org", "https://example.net"]);
        assert_eq!(uri(&links, 0, 3).as_deref(), Some("https://example.org"));
        assert_eq!(uri(&links, 1, 3).as_deref(), Some("https://example.net"));
    }

    #[test]
    fn hard_wrapped_host_at_column_zero_continues_into_a_path() {
        let lines = screen(16, &["https://github.c", "om/org/repo"]);
        for row in 0..2 {
            assert_eq!(
                uri(&lines, row, 2).as_deref(),
                Some("https://github.com/org/repo")
            );
        }
    }

    #[test]
    fn preserves_balanced_delimiters() {
        let lines = screen(50, &["(https://example.org/path_(x))."]);
        assert_eq!(
            uri(&lines, 0, 4).as_deref(),
            Some("https://example.org/path_(x)")
        );
    }

    #[test]
    fn scheme_is_case_insensitive() {
        let lines = screen(50, &["HtTpS://example.org"]);
        assert_eq!(uri(&lines, 0, 4).as_deref(), Some("HtTpS://example.org"));
    }

    const PR: &str = "https://github.com/HundredBillion/scm.nvim/pull/21";

    /// Claude Code breaks its own lines: the terminal sees two rows, the first
    /// cut one column short of the edge, the second under the indent.
    fn claude_code() -> Vec<Line> {
        screen(
            49,
            &[
                "  I've opened the pull request: https://github.c ",
                "  om/HundredBillion/scm.nvim/pull/21",
                "",
                "  What's your next change?",
            ],
        )
    }

    #[test]
    fn a_url_an_application_broke_across_two_rows_opens_whole_from_either_row() {
        let lines = claude_code();
        assert_eq!(uri(&lines, 0, 40).as_deref(), Some(PR));
        assert_eq!(uri(&lines, 1, 2).as_deref(), Some(PR));
        assert_eq!(uri(&lines, 1, 30).as_deref(), Some(PR));
    }

    #[test]
    fn a_wrapped_url_covers_its_cells_on_each_row_and_nothing_else() {
        let (_, span) = link(&claude_code(), 0, 40).unwrap_or_default_link();
        assert_eq!(
            span,
            HyperlinkSpan {
                row: 0,
                start_column: 32,
                end_column: 36,
                rows: 2,
                left_column: 2,
                right_column: 48,
            }
        );
        assert!(span.contains(CellPosition { row: 0, column: 47 }));
        assert!(!span.contains(CellPosition { row: 0, column: 48 }));
        assert!(!span.contains(CellPosition { row: 1, column: 1 }));
        assert!(!span.contains(CellPosition { row: 1, column: 36 }));
        assert_eq!(uri(&claude_code(), 1, 40), None, "past the link's end");
        assert_eq!(uri(&claude_code(), 3, 4), None, "the next paragraph");
    }

    #[test]
    fn a_url_the_terminal_wrapped_follows_its_wrap_mark() {
        let lines = screen(20, &["see https://example.\u{21b5}", "com/a/b/c done"]);
        assert_eq!(
            uri(&lines, 0, 8).as_deref(),
            Some("https://example.com/a/b/c")
        );
        assert_eq!(
            uri(&lines, 1, 3).as_deref(),
            Some("https://example.com/a/b/c")
        );
        assert_eq!(uri(&lines, 1, 11), None);
    }

    #[test]
    fn a_url_runs_across_as_many_rows_as_it_was_cut_into() {
        let lines = screen(
            24,
            &[
                "  https://example.com/aa",
                "  aaaaaaaaaaaaaaaaaaaaaa",
                "  bbbb.",
            ],
        );
        let whole = "https://example.com/aaaaaaaaaaaaaaaaaaaaaaaabbbb";
        assert_eq!(
            link(&lines, 1, 2).map(|(_, span)| span.rows),
            Some(3),
            "three rows"
        );
        assert_eq!(uri(&lines, 2, 3).as_deref(), Some(whole));
        assert_eq!(uri(&lines, 0, 2).as_deref(), Some(whole));
    }

    #[test]
    fn a_url_that_ends_short_of_the_edge_is_not_joined_to_the_next_row() {
        let lines = screen(40, &["  Merged: https://example.com/pull/7", "  thanks"]);
        assert_eq!(
            uri(&lines, 0, 12).as_deref(),
            Some("https://example.com/pull/7")
        );
        assert_eq!(uri(&lines, 1, 3), None);
    }

    #[test]
    fn a_next_row_indented_past_where_the_url_began_is_not_its_end() {
        let lines = screen(30, &["https://example.com/abcdefghi ", "      code block"]);
        assert_eq!(
            uri(&lines, 0, 3).as_deref(),
            Some("https://example.com/abcdefghi")
        );
    }

    #[test]
    fn a_url_cut_at_a_pane_border_continues_in_its_own_pane() {
        let lines = screen(
            40,
            &[
                "  go https://example.com/a \u{2502} other pane",
                "  bc/d                     \u{2502} more text",
            ],
        );
        assert_eq!(
            uri(&lines, 0, 6).as_deref(),
            Some("https://example.com/abc/d")
        );
        assert_eq!(uri(&lines, 1, 32), None);
    }

    #[test]
    fn a_url_beside_a_pane_border_does_not_take_the_border() {
        let lines = screen(40, &["https://example.com/x\u{2502}right pane"]);
        assert_eq!(uri(&lines, 0, 3).as_deref(), Some("https://example.com/x"));
    }

    #[test]
    fn closing_punctuation_on_the_last_row_is_left_out() {
        let lines = screen(27, &["(see https://example.com/x/", "y)."]);
        assert_eq!(
            uri(&lines, 1, 0).as_deref(),
            Some("https://example.com/x/y")
        );
    }

    trait OrDefaultLink {
        fn unwrap_or_default_link(self) -> (String, HyperlinkSpan);
    }

    impl OrDefaultLink for Option<(String, HyperlinkSpan)> {
        fn unwrap_or_default_link(self) -> (String, HyperlinkSpan) {
            self.unwrap_or_else(|| (String::new(), HyperlinkSpan::single(u16::MAX, 0, 0)))
        }
    }
}
