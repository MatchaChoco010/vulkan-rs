#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cell {
    Lines(Vec<String>),
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Table {
    pub(crate) title: Option<String>,
    pub(crate) header: Option<Vec<Cell>>,
    pub(crate) rows: Vec<Vec<Cell>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    NoTable,
    Unterminated,
    LineAbove,
    Columns,
    Format,
    Separator,
    Footer,
    SlashLine,
    TextBeforeTheFirstCell,
    Span,
    Repeat,
    NoCells,
    Uneven,
}

impl Refused {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Refused::NoTable => "it has no table delimiter",
            Refused::Unterminated => "no delimiter closes it",
            Refused::LineAbove => "a line above it is no attribute list, anchor or title",
            Refused::Columns => {
                "its `cols` give a column a style, or more columns than can be counted"
            }
            Refused::Format => "it is not in the format psv",
            Refused::Separator => "it has a separator of its own",
            Refused::Footer => "it has a footer",
            Refused::SlashLine => "it has a `////` line, which Asciidoctor keeps as cell text",
            Refused::TextBeforeTheFirstCell => "it has text before its first cell",
            Refused::Span => "a cell spans columns or rows",
            Refused::Repeat => "a cell is repeated over several columns",
            Refused::NoCells => "it has no cells",
            Refused::Uneven => "its cells do not fill its rows",
        }
    }
}

struct RawCell {
    style: Option<char>,
    line: usize,
    starts_its_line: bool,
    content: String,
}

fn attribute_entries(list: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut entry = String::new();
    let mut quoted = false;
    for c in list.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => entries.push(std::mem::take(&mut entry).trim().to_string()),
            c => entry.push(c),
        }
    }
    entries.push(entry.trim().to_string());
    entries
}

#[derive(Debug, PartialEq, Eq)]
struct ColumnSpec {
    columns: Option<usize>,
    styled: bool,
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
}

fn column_spec(record: &str) -> Option<ColumnSpec> {
    let (columns, rest) = match record.split_once('*') {
        Some((multiplier, rest)) if is_digits(multiplier) => (multiplier.parse().ok(), rest),
        Some(_) => return None,
        None => (Some(1), record),
    };
    let alignment = ['<', '^', '>'];
    let horizontal = rest.strip_prefix(alignment);
    let rest = match (horizontal, horizontal.unwrap_or(rest).strip_prefix('.')) {
        (Some(_), Some(vertical)) => vertical.strip_prefix(alignment).unwrap_or(vertical),
        (None, Some(vertical)) => vertical.strip_prefix(alignment)?,
        (Some(after_the_alignment), None) => after_the_alignment,
        (None, None) => rest,
    };
    let after_digits = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = match rest.strip_prefix('~') {
        Some(after_the_width) => after_the_width,
        None if after_digits.len() < rest.len() => {
            after_digits.strip_prefix('%').unwrap_or(after_digits)
        }
        None => rest,
    };
    let mut style = rest.chars();
    match (style.next(), style.next()) {
        (None, _) => Some(ColumnSpec {
            columns,
            styled: false,
        }),
        (Some(style), None) if style.is_ascii_lowercase() => Some(ColumnSpec {
            columns,
            styled: true,
        }),
        _ => None,
    }
}

fn column_count(cols: &str) -> Option<usize> {
    let cols = cols.replace(' ', "");
    if is_digits(&cols) && (cols == "0" || !cols.starts_with('0')) {
        return cols.parse().ok();
    }
    if cols.is_empty() {
        return Some(0);
    }
    let separator = if cols.contains(',') { ',' } else { ';' };
    let mut count = 0usize;
    for record in cols.split(separator) {
        match column_spec(record) {
            Some(ColumnSpec { styled: true, .. }) => return None,
            Some(ColumnSpec { columns, .. }) => count = count.checked_add(columns?)?,
            None => {}
        }
    }
    Some(count)
}

#[derive(Debug, PartialEq, Eq)]
struct CellSpec {
    spans: bool,
    repeats: bool,
    style: Option<char>,
}

fn cell_spec(token: &str) -> Option<CellSpec> {
    let factor_len = token
        .find(|c: char| !(c == '.' || c.is_ascii_digit()))
        .unwrap_or(token.len());
    let factor = &token[..factor_len];
    let has_a_factor = token[factor_len..].starts_with(['+', '*'])
        && factor.matches('.').count() <= 1
        && factor
            .split_once('.')
            .map_or(!factor.is_empty(), |(columns, rows)| {
                !columns.is_empty() || !rows.is_empty()
            });
    let spans = has_a_factor && token[factor_len..].starts_with('+');
    let repeats = has_a_factor && !spans;
    let mut rest = if has_a_factor {
        &token[factor_len + 1..]
    } else {
        token
    };
    let alignment = ['<', '^', '>'];
    let horizontal = rest.starts_with(alignment);
    if horizontal {
        rest = &rest[1..];
    }
    if let Some(after) = rest.strip_prefix('.') {
        let vertical = after.starts_with(alignment);
        if !horizontal && !vertical {
            return None;
        }
        rest = if vertical { &after[1..] } else { after };
    }
    let mut chars = rest.chars();
    let style = match (chars.next(), chars.next()) {
        (None, _) => None,
        (Some(style), None) if style.is_ascii_lowercase() => Some(style),
        _ => return None,
    };
    (!token.is_empty()).then_some(CellSpec {
        spans,
        repeats,
        style,
    })
}

fn raw_cells(content: &[&str]) -> Result<Vec<RawCell>, Refused> {
    let mut cells = Vec::<RawCell>::new();
    for (line_index, line) in content.iter().enumerate() {
        let mut segment_start = 0;
        let mut escaped = false;
        for (index, c) in line.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' {
                escaped = true;
                continue;
            }
            if c != '|' {
                continue;
            }
            let before = &line[segment_start..index];
            let after_space = before
                .char_indices()
                .rev()
                .find(|(_, c)| *c == ' ' || *c == '\t')
                .map(|(space, c)| space + c.len_utf8());
            let token_start = match after_space {
                Some(start) => Some(start),
                None if segment_start == 0 => Some(0),
                None => None,
            };
            let spec = token_start.and_then(|start| Some((start, cell_spec(&before[start..])?)));
            let (text, style) = match spec {
                Some((_, CellSpec { spans: true, .. })) => return Err(Refused::Span),
                Some((_, CellSpec { repeats: true, .. })) => return Err(Refused::Repeat),
                Some((start, CellSpec { style, .. })) => (&before[..start], style),
                None => (before, None),
            };
            match cells.last_mut() {
                Some(cell) => cell.content.push_str(text),
                None if !text.trim().is_empty() => return Err(Refused::TextBeforeTheFirstCell),
                None => {}
            }
            cells.push(RawCell {
                style,
                line: line_index,
                starts_its_line: segment_start == 0 && text.trim().is_empty(),
                content: String::new(),
            });
            segment_start = index + 1;
        }
        match cells.last_mut() {
            Some(cell) => {
                cell.content.push_str(&line[segment_start..]);
                cell.content.push('\n');
            }
            None if !line.trim().is_empty() => return Err(Refused::TextBeforeTheFirstCell),
            None => {}
        }
    }
    Ok(cells)
}

fn is_block_attribute(line: &str) -> bool {
    line.starts_with('[') && line.ends_with(']') && !line.starts_with("[[")
}

fn is_ordered_list_item(line: &str) -> bool {
    line.trim_start_matches(|c: char| c.is_ascii_digit())
        .starts_with('.')
}

fn asciidoc_lines(content: &str) -> Option<Vec<String>> {
    let lines = content.lines().map(str::trim).collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line == "[latexmath]" && lines.get(index + 1) == Some(&"++++") {
            let close = (index + 2..lines.len()).find(|close| lines[*close] == "++++")?;
            let body = lines[index + 2..close]
                .iter()
                .flat_map(|line| line.split_whitespace())
                .collect::<Vec<_>>()
                .join(" ");
            out.push(format!("latexmath:[{body}]"));
            index = close + 1;
            continue;
        }
        let starts_a_block = is_block_attribute(line)
            || ["----", "====", "....", "++++", "****", "--"].contains(&line)
            || line.starts_with(['*', '-', '.'])
            || line.starts_with("include::")
            || line.starts_with("image::")
            || line.starts_with('!')
            || is_ordered_list_item(line);
        if starts_a_block {
            return None;
        }
        out.push(line.to_string());
        index += 1;
    }
    Some(out)
}

fn cell(raw: &RawCell) -> Cell {
    let content = raw.content.replace("\\|", "|");
    if content.trim().is_empty() {
        return Cell::Lines(Vec::new());
    }
    let lines = match raw.style {
        None | Some('d') => Some(
            content
                .lines()
                .map(|line| line.trim().to_string())
                .collect(),
        ),
        Some('a') => asciidoc_lines(&content),
        Some(_) => None,
    };
    let unsupported = || Cell::Unsupported(content.trim().to_string());
    let Some(lines) = lines else {
        return unsupported();
    };
    let first = lines.iter().position(|line| !line.is_empty());
    let last = lines.iter().rposition(|line| !line.is_empty());
    let (Some(first), Some(last)) = (first, last) else {
        return Cell::Lines(Vec::new());
    };
    let mut out = Vec::<String>::new();
    let mut continued = false;
    for line in &lines[first..=last] {
        if line.is_empty() || line == "+" {
            return unsupported();
        }
        let (text, breaks) = match line.strip_suffix(" +") {
            Some(text) => (text.trim_end(), true),
            None => (line.as_str(), false),
        };
        match out.last_mut() {
            Some(previous) if continued => {
                previous.push('\n');
                previous.push_str(text);
            }
            _ => out.push(text.to_string()),
        }
        continued = !breaks;
    }
    Cell::Lines(out)
}

pub(crate) fn read(text: &str) -> Result<Table, Refused> {
    let lines = text.lines().collect::<Vec<_>>();
    let open = lines
        .iter()
        .position(|line| {
            let line = line.trim_end();
            line.len() >= 4 && line.starts_with('|') && line[1..].chars().all(|c| c == '=')
        })
        .ok_or(Refused::NoTable)?;
    let delimiter = lines[open].trim_end();
    let close = open
        + 1
        + lines[open + 1..]
            .iter()
            .position(|line| line.trim_end() == delimiter)
            .ok_or(Refused::Unterminated)?;

    let mut title = None;
    let mut columns = None;
    let mut header_option = None;
    for line in &lines[..open] {
        let line = line.trim();
        if line.starts_with("[[") {
            continue;
        } else if let Some(text) = line.strip_prefix('.') {
            title = Some(text.trim().to_string());
        } else if let Some(list) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            for entry in attribute_entries(list) {
                let (key, value) = entry.split_once('=').unwrap_or((&entry, ""));
                let options = match key.trim() {
                    "cols" => {
                        let count = column_count(value.trim().trim_matches('"'));
                        columns = Some(count.ok_or(Refused::Columns)?).filter(|count| *count > 0);
                        continue;
                    }
                    "format" if value.trim().trim_matches('"') != "psv" => {
                        return Err(Refused::Format);
                    }
                    "separator" => return Err(Refused::Separator),
                    "options" | "opts" => value.trim().trim_matches('"').to_string(),
                    option if option.starts_with('%') => option.to_string(),
                    _ => continue,
                };
                for option in options.split(['%', ',']).map(str::trim) {
                    match option {
                        "header" => header_option = Some(true),
                        "noheader" => header_option = Some(false),
                        "footer" => return Err(Refused::Footer),
                        _ => {}
                    }
                }
            }
        } else {
            return Err(Refused::LineAbove);
        }
    }

    let content = lines[open + 1..close]
        .iter()
        .copied()
        .filter(|line| !line.starts_with("//") || line.starts_with("///"))
        .collect::<Vec<_>>();
    if content.iter().any(|line| line.starts_with("////")) {
        return Err(Refused::SlashLine);
    }
    let cells = raw_cells(&content)?;
    let first_line = cells.first().ok_or(Refused::NoCells)?.line;
    let columns = match columns {
        Some(columns) => columns,
        None => cells
            .iter()
            .position(|cell| cell.line > first_line && cell.starts_its_line)
            .unwrap_or(cells.len()),
    };
    if cells.len() % columns != 0 {
        return Err(Refused::Uneven);
    }
    let is_blank = |line: &&str| line.trim().is_empty();
    let after_the_gap = content.iter().skip(1).position(|line| !is_blank(line));
    let implicit_header = first_line == 0
        && content.get(1).is_some_and(is_blank)
        && after_the_gap.is_none_or(|skipped| {
            cells
                .iter()
                .any(|cell| cell.line == skipped + 1 && cell.starts_its_line)
        });
    let mut rows = cells
        .chunks(columns)
        .map(|row| row.iter().map(cell).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let header = header_option
        .unwrap_or(implicit_header)
        .then(|| rows.remove(0));
    Ok(Table {
        title,
        header,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Option<Table> {
        super::read(text).ok()
    }

    #[test]
    fn a_table_that_is_refused_says_why() {
        let refused = |lines: &[&str]| super::read(&lines.join("\n")).err();
        let rows = ["|ename:VK_A |one", "|ename:VK_B |two"];
        let table = |above: &[&str], content: &[&str]| {
            let mut lines = above.to_vec();
            lines.push("|===");
            lines.extend(content);
            lines.push("|===");
            refused(&lines)
        };
        for (reason, got) in [
            (Refused::NoTable, refused(&["|a |b"])),
            (Refused::Unterminated, refused(&["|===", "|a |b"])),
            (Refused::LineAbove, table(&["text"], &rows)),
            (Refused::Columns, table(&["[cols=\"1,1a\"]"], &rows)),
            (Refused::Format, table(&["[format=csv]"], &rows)),
            (Refused::Separator, table(&["[separator=!]"], &rows)),
            (
                Refused::Footer,
                table(&["[options=\"header,footer\"]"], &rows),
            ),
            (
                Refused::SlashLine,
                table(&[], &["|a |b", "////", "x", "////"]),
            ),
            (Refused::TextBeforeTheFirstCell, table(&[], &["text |a |b"])),
            (
                Refused::TextBeforeTheFirstCell,
                table(&[], &["text", "|a |b"]),
            ),
            (Refused::Span, table(&[], &["2+|a", "|b |c"])),
            (Refused::Span, table(&[], &["|a .2+|b", "|c"])),
            (Refused::Repeat, table(&[], &["2*|a", "|b |c"])),
            (Refused::NoCells, table(&[], &[""])),
            (Refused::Uneven, table(&["[cols=\"1,1\"]"], &["|a |b |c"])),
        ] {
            assert_eq!(got, Some(reason), "{}", reason.reason());
        }
        assert_eq!(
            table(&[".Title", "[[anchor]]", "[cols=\"1,1\"]"], &rows),
            None
        );
    }

    #[test]
    fn an_empty_cell_is_empty_whatever_its_style() {
        let table = table(&[
            "[cols=\"1,1,1\"]",
            "|===",
            "|ename:VK_A m| a|  ",
            "|ename:VK_B x|",
            "  |",
            "|===",
        ]);
        assert_eq!(
            table.rows[0],
            vec![lines(&["ename:VK_A"]), lines(&[]), lines(&[])]
        );
        assert_eq!(
            table.rows[1],
            vec![lines(&["ename:VK_B"]), lines(&[]), lines(&[])]
        );
    }
    use crate::test_support::{proptest_config, run_with_the_tool};
    use proptest::prelude::*;

    fn dumped_tables(source: &[&str]) -> Option<Result<Vec<String>, String>> {
        let steps = [
            "with tempfile.TemporaryDirectory() as directory:",
            "    source = pathlib.Path(directory) / 'page.adoc'",
            "    source.write_text(sys.stdin.read())",
            "    generated = {'sync/rows.adoc': ['|ename:VK_ROW |from the registry']}",
            "    lines = list(tool.spec_lines(source, set(), generated=generated))",
            "not_read = set()",
            "tables = tool.spec_tables('chapters/page.adoc', lines, [], not_read)",
            "print('\\n'.join(['not read: ' + ' '.join(sorted(not_read)), *(table['text'] for table in tables)]))",
        ];
        let dumped = run_with_the_tool(&steps, &[], &source.join("\n"))?;
        Some(dumped.map(|dumped| dumped.lines().map(str::to_string).collect()))
    }

    const FORMATS: &str = r"include::\{generated\}/formats/";
    const SPIRV: &str = r"include::\{generated\}/spirvcap/";
    const VULKAN_SC: &str = r"include::\{chapters\}/\S+\[tag=sc\w+\]";

    #[test]
    fn the_dump_has_the_rows_that_a_table_takes_from_a_file_of_the_registry() {
        let Some(tables) = dumped_tables(&[
            ".Rows",
            "|====",
            "|Value |Use",
            "include::{generated}/sync/rows.adoc[]",
            "|====",
            "",
            ".Planes",
            "|====",
            "|ename:VK_FORMAT |Plane",
            "include::{generated}/formats/planeformat.adoc[]",
            "|====",
            "",
            "|====",
            "|Capability",
            "include::{generated}/spirvcap/captable.adoc[]",
            "include::{generated}/formats/more.adoc[]",
            "|====",
            "",
            "|====",
            "| <<chapter,Chapter>> a| include::{chapters}/chapter.adoc[tag=scremoved]",
            "| ename:VK_VALUE a|include::{chapters}/other.adoc[tag=scdeviation]",
            "|====",
        ]) else {
            return;
        };
        assert_eq!(
            tables,
            Ok([
                format!("not read: {VULKAN_SC} {FORMATS} {SPIRV}").as_str(),
                ".Rows",
                "|====",
                "|Value |Use",
                "|ename:VK_ROW |from the registry",
                "|====",
            ]
            .map(str::to_string)
            .to_vec()),
            "a table with an include that is declared as not read is left out"
        );
    }

    #[test]
    fn the_dump_stops_at_a_table_with_an_include_that_is_not_read_or_declared() {
        for (line, include) in [
            (
                "include::{generated}/sync/other.adoc[]",
                "include::{generated}/sync/other.adoc[]",
            ),
            (
                "include::{generated}/format/planeformat.adoc[]",
                "include::{generated}/format/planeformat.adoc[]",
            ),
            (
                "include::{chapters}/rows.adoc[]",
                "include::{chapters}/rows.adoc[]",
            ),
            (
                "| ename:VK_OTHER a| include::{chapters}/rows.adoc[tag=rows]",
                "include::{chapters}/rows.adoc[tag=rows]",
            ),
            (
                "|ename:VK_OTHER |include::{generated}/sync/cell.adoc[]",
                "include::{generated}/sync/cell.adoc[]",
            ),
        ] {
            let source = ["|====", "|ename:VK_VALUE |Use", line, "|===="];
            let Some(tables) = dumped_tables(&source) else {
                return;
            };
            let error = tables.expect_err(line);
            assert!(
                error.contains(&format!(
                    "chapters/page.adoc: a table includes a file that is not read: {include}."
                )),
                "{error}"
            );
        }
        let Some(tables) = dumped_tables(&[
            "include::{generated}/sync/other.adoc[]",
            "",
            "|====",
            "|ename:VK_VALUE |Use",
            "|see the include::directive of ename:VK_VALUE",
            "|====",
        ]) else {
            return;
        };
        assert_eq!(
            tables.map(|tables| tables.len()),
            Ok(5),
            "an include outside the table, and the word in the text of a cell, do not concern it"
        );
    }

    #[test]
    fn the_dump_stops_when_no_table_has_an_include_that_is_declared_as_not_read() {
        let check = |used: &[&str]| {
            let steps = ["tool.spec_check_table_includes_not_read(set(sys.stdin.read().split()))"];
            run_with_the_tool(&steps, &[], &used.join(" "))
        };
        let Some(checked) = check(&[FORMATS, SPIRV, VULKAN_SC]) else {
            return;
        };
        assert_eq!(checked.as_deref(), Ok(""));
        for (used, unused) in [
            (vec![FORMATS, VULKAN_SC], SPIRV.to_string()),
            (vec![], format!("{VULKAN_SC}, {FORMATS}, {SPIRV}")),
        ] {
            let error = check(&used).expect("the tool runs").expect_err(&unused);
            assert!(
                error.contains(&format!(
                    "SPEC_TABLE_INCLUDES_NOT_READ declares {unused}, and no table of the \
                     specification has such an include"
                )),
                "{error}"
            );
        }
    }

    #[test]
    fn the_dump_stops_when_a_format_has_no_list_item_while_the_tables_of_formats_are_not_read() {
        let check = |page: &str, described: &str| {
            let steps = [
                "fields = [types.SimpleNamespace(name=name) for name in ('VK_FORMAT_A', 'VK_FORMAT_B', 'VK_FORMAT_C')]",
                "vk = types.SimpleNamespace(enums={'VkFormat': types.SimpleNamespace(fields=fields)})",
                "items = [{'name': name} for name in sys.stdin.read().split()]",
                "docs = {'pages': [{'name': 'VkOther', 'items': []}, {'name': sys.argv[2], 'items': items}]}",
                "tool.spec_check_formats_have_list_items(vk, docs)",
            ];
            run_with_the_tool(&steps, &[page], described)
        };
        let all = "VK_FORMAT_C VK_FORMAT_A VK_FORMAT_B VK_FORMAT_OLD";
        let Some(without_the_page) = check("VkFormats", all) else {
            return;
        };
        let error = without_the_page.expect_err("no page of the formats");
        assert!(
            error.contains(
                "RuntimeError: the specification has no reference page VkFormat, and the tables \
                 of formats are not read (SPEC_TABLE_INCLUDES_NOT_READ)"
            ),
            "{error}"
        );
        let check = |described: &str| check("VkFormat", described);
        assert_eq!(check(all).expect("the tool runs").as_deref(), Ok(""));
        let error = check("VK_FORMAT_B")
            .expect("the tool runs")
            .expect_err("two formats have no list item");
        assert!(
            error.contains(
                "the page VkFormat has no list item for VK_FORMAT_A, VK_FORMAT_C, and the \
                 tables of formats are not read (SPEC_TABLE_INCLUDES_NOT_READ)"
            ),
            "{error}"
        );
    }

    fn dumped_specification(formats: &[&str], chapter: &[&str]) -> Option<Result<String, String>> {
        let steps = [
            "flags = types.SimpleNamespace(flags=[])",
            "formats = types.SimpleNamespace(fields=[types.SimpleNamespace(name=name) for name in sys.argv[2:]])",
            "vk = types.SimpleNamespace(bitmasks={'VkPipelineStageFlagBits2': flags, 'VkAccessFlagBits2': flags}, enums={'VkFormat': formats}, extensions={})",
            "with tempfile.TemporaryDirectory() as directory:",
            "    tool.REGISTRY = pathlib.Path(directory) / 'registry'",
            "    tool.DOCS = pathlib.Path(directory) / 'docs'",
            "    for name, text in (('registry/vk.xml', '<registry/>'), ('docs/config/attribs.adoc', ''), ('docs/chapters/formats.adoc', sys.stdin.read())):",
            "        file = pathlib.Path(directory) / name",
            "        file.parent.mkdir(parents=True, exist_ok=True)",
            "        file.write_text(text)",
            "    docs = tool.spec_docs(vk, set())",
            "items = [item['name'] for page in docs['pages'] for item in page['items']]",
            "print(' '.join([page['name'] for page in docs['pages']] + items + [str(len(docs['tables']))]))",
        ];
        run_with_the_tool(&steps, formats, &chapter.join("\n"))
    }

    const CHAPTER_OF_FORMATS: [&str; 22] = [
        "[open,refpage='VkFormat',desc='Formats',type='enums']",
        "--",
        "  * ename:VK_FORMAT_A specifies a.",
        "  * ename:VK_FORMAT_B specifies b.",
        "",
        "|====",
        "|Format |Use",
        "|ename:VK_FORMAT_A |always",
        "|====",
        "",
        "|====",
        "|ename:VK_FORMAT_A |Plane",
        "include::{generated}/formats/planeformat.adoc[]",
        "|====",
        "--",
        "",
        "|====",
        "| <<chapter,Chapter>> a| include::{chapters}/chapter.adoc[tag=scremoved]",
        "|====",
        "",
        "|====",
        "include::{generated}/spirvcap/captable.adoc[]",
    ];

    #[test]
    fn the_dump_of_the_specification_checks_what_is_declared_about_the_tables_not_read() {
        let chapter = [&CHAPTER_OF_FORMATS[..], &["|===="]].concat();
        let Some(dumped) = dumped_specification(&["VK_FORMAT_B", "VK_FORMAT_A"], &chapter) else {
            return;
        };
        assert_eq!(
            dumped.as_deref().map(str::trim),
            Ok("VkFormat VK_FORMAT_A VK_FORMAT_B 1")
        );
        let error = dumped_specification(&["VK_FORMAT_A", "VK_FORMAT_C"], &chapter)
            .expect("the tool runs")
            .expect_err("a format without a list item");
        assert!(
            error.contains("RuntimeError: the page VkFormat has no list item for VK_FORMAT_C, "),
            "{error}"
        );
        let without_the_last_table = &CHAPTER_OF_FORMATS[..CHAPTER_OF_FORMATS.len() - 2];
        let error = dumped_specification(&["VK_FORMAT_A"], without_the_last_table)
            .expect("the tool runs")
            .expect_err("a declared include that no table has");
        assert!(
            error.contains(&format!(
                "RuntimeError: SPEC_TABLE_INCLUDES_NOT_READ declares {SPIRV}, and no table of \
                 the specification has such an include"
            )),
            "{error}"
        );
    }

    fn tables_not_dumped(
        page: &str,
        file: &str,
        source: &[&str],
    ) -> Option<Result<String, String>> {
        let steps = [
            "member = lambda name, *aliases: types.SimpleNamespace(name=name, aliases=list(aliases))",
            "shades = types.SimpleNamespace(fields=[member('VK_SHADE_A', 'VK_SHADE_OLD')])",
            "tints = types.SimpleNamespace(flags=[member('VK_TINT_A_BIT')])",
            "vk = types.SimpleNamespace(enums={'VkShade': shades}, bitmasks={'VkTint': tints})",
            "page = lambda name, file: {'name': name, 'aliases': [name + 'KHR'], 'file': file}",
            "docs = {'pages': [page('VkShade', 'chapters/shades.adoc'), page('VkTint', 'chapters/tints.adoc'), page('VkOther', 'chapters/shades.adoc')]}",
            "lines = ['[open,refpage=', '--', *sys.stdin.read().splitlines(), '--']",
            "blocks = [(0, len(lines) - 1, sys.argv[2])] if sys.argv[2] else []",
            "not_dumped = []",
            "dumped = tool.spec_tables(sys.argv[3], lines, blocks, set(), not_dumped)",
            "print(len(dumped), len(not_dumped), tool.spec_check_rows_with_bare_names(vk, docs, [*dumped, *not_dumped]))",
        ];
        run_with_the_tool(&steps, &[page, file], &source.join("\n"))
    }

    #[test]
    fn a_row_that_starts_with_a_value_without_ename_where_it_may_describe_it_stops_the_dump() {
        let run = |page: &str, file: &str, row: &str| {
            let source = [
                ".Shades",
                "[options=\"header\"]",
                "|====",
                "| Value | Use",
                row,
                "|====",
            ];
            tables_not_dumped(page, file, &source)
        };
        let Some(elsewhere) = run("", "chapters/other.adoc", "| VK_SHADE_A | dark") else {
            return;
        };
        assert_eq!(
            elsewhere.as_deref().map(str::trim),
            Ok("0 1 [('chapters/other.adoc', 'VK_SHADE_A')]"),
            "a table in another file than the page of the type could not describe the value"
        );
        for (page, file, row, value, owner) in [
            (
                "VkShade",
                "chapters/shades.adoc",
                "| VK_SHADE_A | dark",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "",
                "chapters/shades.adoc",
                "| VK_SHADE_A | dark",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "VkShade",
                "chapters/shades.adoc",
                "| VK_SHADE_A | ename:VK_SHADE_A",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "VkOther",
                "chapters/shades.adoc",
                "| VK_SHADE_OLD | dark",
                "VK_SHADE_OLD",
                "VkShade",
            ),
            (
                "VkTint",
                "chapters/other.adoc",
                "| VK_TINT_A_BIT |",
                "VK_TINT_A_BIT",
                "VkTint",
            ),
            (
                "VkShade",
                "chapters/shades.adoc",
                "a| VK_SHADE_A | dark",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "VkShade",
                "chapters/shades.adoc",
                "^.^m|VK_SHADE_A | dark",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "VkShade",
                "chapters/shades.adoc",
                "2+|VK_SHADE_A",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "VkShade",
                "chapters/shades.adoc",
                "| VK_TINT_A_BIT, VK_SHADE_A | dark",
                "VK_SHADE_A",
                "VkShade",
            ),
            (
                "VkShade",
                "chapters/shades.adoc",
                "| VK_SHADE_A, +",
                "VK_SHADE_A",
                "VkShade",
            ),
        ] {
            let error = run(page, file, row).expect("the tool runs").expect_err(row);
            let place = if page.is_empty() { file } else { page };
            assert!(
                error.contains(&format!(
                    "RuntimeError: {place}: a table starts a row with {value} without `ename:`, \
                     where the row may describe a value of {owner}: {}. The generator reads a \
                     row only by the `ename:` of its first cell: teach `values_named` of \
                     crates/vulkan-codegen/src/docs/mod.rs to read the bare name as a value, \
                     and spec_tables to dump such a table",
                    row.trim()
                )),
                "{error}"
            );
        }
        for (row, what) in [
            ("| VK_SHADE_B | dark", "a name that is no value"),
            (
                "| dark VK_SHADE_A | dark",
                "a name after the start of a row",
            ),
            ("| VK_SHADE_A and more | dark", "words after the name"),
        ] {
            assert_eq!(
                run("VkShade", "chapters/shades.adoc", row)
                    .expect("the tool runs")
                    .as_deref()
                    .map(str::trim),
                Ok("0 1 []"),
                "{what}"
            );
        }
        assert_eq!(
            run(
                "VkShade",
                "chapters/shades.adoc",
                "| ename:VK_SHADE_A | dark"
            )
            .expect("the tool runs")
            .as_deref()
            .map(str::trim),
            Ok("1 0 []"),
            "a table with `ename:` is dumped"
        );
        let included = run(
            "VkShade",
            "chapters/shades.adoc",
            "| VK_SHADE_A | dark\ninclude::{generated}/formats/rows.adoc[]",
        )
        .expect("the tool runs")
        .expect_err("a table with an include that is not read is checked too");
        assert!(
            included.contains(
                "RuntimeError: VkShade: a table starts a row with VK_SHADE_A without `ename:`"
            ),
            "{included}"
        );
    }

    fn lines(lines: &[&str]) -> Cell {
        Cell::Lines(lines.iter().map(|line| line.to_string()).collect())
    }

    fn table(text: &[&str]) -> Table {
        read(&text.join("\n")).unwrap_or_else(|| panic!("a table: {text:?}"))
    }

    #[test]
    fn a_table_with_a_header_option_and_column_widths_has_a_title_header_and_rows() {
        let table = table(&[
            "[[framebuffer-blend-factors-table]]",
            ".Blend Factors",
            "[width=\"100%\",options=\"header\",align=\"center\",cols=\"59%,28%,13%\"]",
            "|====",
            "|elink:VkBlendFactor        | RGB [eq]#(S~r~,S~g~,S~b~)# | Alpha",
            "|ename:VK_BLEND_FACTOR_ZERO | [eq]#(0,0,0)#              | [eq]#0#",
            "|ename:VK_BLEND_FACTOR_ONE  | [eq]#(1,1,1)#              | [eq]#1#",
            "|====",
        ]);
        assert_eq!(table.title.as_deref(), Some("Blend Factors"));
        assert_eq!(
            table.header,
            Some(vec![
                lines(&["elink:VkBlendFactor"]),
                lines(&["RGB [eq]#(S~r~,S~g~,S~b~)#"]),
                lines(&["Alpha"]),
            ])
        );
        assert_eq!(
            table.rows,
            vec![
                vec![
                    lines(&["ename:VK_BLEND_FACTOR_ZERO"]),
                    lines(&["[eq]#(0,0,0)#"]),
                    lines(&["[eq]#0#"]),
                ],
                vec![
                    lines(&["ename:VK_BLEND_FACTOR_ONE"]),
                    lines(&["[eq]#(1,1,1)#"]),
                    lines(&["[eq]#1#"]),
                ],
            ]
        );
    }

    #[test]
    fn cells_span_lines_and_hard_line_breaks_separate_their_lines() {
        let table = table(&[
            "[width=\"100%\",cols=\"45%,30%,25%\",options=\"header\",align=\"center\"]",
            "|====",
            "|elink:VkBlendOp | RGB Components | Alpha Component",
            "",
            "|ename:VK_BLEND_OP_ADD",
            "| [eq]#R = R~s0~ {plus} R~d~# +",
            "  [eq]#G = G~s0~# +",
            "  [eq]#B = B~s0~ {plus}",
            "  B~d~#",
            "| [eq]#A = A~s0~#",
            "",
            "|ename:VK_BLEND_OP_MIN",
            "| [eq]#R = min(R~s0~,R~d~)#",
            "| [eq]#A = min(A~s0~,A~d~)#",
            "|====",
        ]);
        assert_eq!(table.title, None);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(
            table.rows[0][1],
            lines(&[
                "[eq]#R = R~s0~ {plus} R~d~#",
                "[eq]#G = G~s0~#",
                "[eq]#B = B~s0~ {plus}\nB~d~#",
            ])
        );
        assert_eq!(table.rows[0][2], lines(&["[eq]#A = A~s0~#"]));
    }

    #[test]
    fn asciidoc_cells_turn_latexmath_blocks_into_inline_math() {
        let table = table(&[
            ".Advanced Blend Overlap Modes",
            "[width=\"80%\",options=\"header\"]",
            "|====",
            "| Overlap Mode                             | Weighting Equations",
            "| ename:VK_BLEND_OVERLAP_UNCORRELATED_EXT a|",
            "[latexmath]",
            "++++",
            "                  \\begin{aligned}",
            "                    p_0(A_s,A_d)    & = A_sA_d \\\\",
            "                  \\end{aligned}",
            "++++",
            "",
            "| ename:VK_BLEND_OVERLAP_CONJOINT_EXT     a|",
            "* a list item",
            "|====",
        ]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(
            table.rows[0],
            vec![
                lines(&["ename:VK_BLEND_OVERLAP_UNCORRELATED_EXT"]),
                lines(&[
                    "latexmath:[\\begin{aligned} p_0(A_s,A_d) & = A_sA_d \\\\ \\end{aligned}]"
                ]),
            ]
        );
        assert!(matches!(table.rows[1][1], Cell::Unsupported(_)));
    }

    #[test]
    fn without_column_widths_the_first_line_counts_the_columns() {
        let table = table(&[
            "[options=\"header\"]",
            "|====",
            "| Shading Rate | Width | Height",
            "| ename:VK_SHADING_RATE_A | 0 | 0",
            "// a comment line",
            "| ename:VK_SHADING_RATE_B | 1 | 2",
            "|====",
        ]);
        assert_eq!(table.header.as_ref().map(Vec::len), Some(3));
        assert_eq!(
            table.rows,
            vec![
                vec![
                    lines(&["ename:VK_SHADING_RATE_A"]),
                    lines(&["0"]),
                    lines(&["0"]),
                ],
                vec![
                    lines(&["ename:VK_SHADING_RATE_B"]),
                    lines(&["1"]),
                    lines(&["2"]),
                ],
            ]
        );
    }

    #[test]
    fn rows_with_empty_cells_and_escaped_bars_keep_their_columns() {
        let table = table(&[
            "[cols=\"67%,33%\",options=\"header\"]",
            "|====",
            "|*Common Tokens* | *Command Data*",
            "|ename:VK_TOKEN_A | `u32[]` raw data",
            "|*Compute Tokens*|",
            "|ename:VK_TOKEN_B | a \\| b",
            "|====",
        ]);
        assert_eq!(
            table.header,
            Some(vec![
                lines(&["*Common Tokens*"]),
                lines(&["*Command Data*"])
            ])
        );
        assert_eq!(
            table.rows[1],
            vec![lines(&["*Compute Tokens*"]), lines(&[])]
        );
        assert_eq!(table.rows[2][1], lines(&["a | b"]));
    }

    #[test]
    fn a_first_line_followed_by_an_empty_line_is_an_implicit_header() {
        let implicit = table(&[
            "[cols=\"1,1\"]",
            "|====",
            "|Mode |Result",
            "",
            "|ename:VK_A |one",
            "|====",
        ]);
        assert_eq!(
            implicit.header,
            Some(vec![lines(&["Mode"]), lines(&["Result"])])
        );
        let none = table(&[
            "[width=\"70%\"]",
            "|====",
            "|ename:VK_A",
            "|ename:VK_B",
            "|====",
        ]);
        assert_eq!(none.header, None);
        assert_eq!(none.rows.len(), 2);
        let refused = table(&[
            "[cols=\"1,1\",options=\"noheader\"]",
            "|====",
            "|Mode |Result",
            "",
            "|ename:VK_A |one",
            "|====",
        ]);
        assert_eq!(refused.header, None);
        assert_eq!(refused.rows.len(), 2);
    }

    fn header_and_rows(content: &[&str]) -> (Option<Vec<Cell>>, Vec<Vec<Cell>>) {
        let mut text = vec!["[cols=\"1,1\"]", "|==="];
        text.extend(content);
        text.push("|===");
        let table = table(&text);
        (table.header, table.rows)
    }

    fn row(cells: &[&str]) -> Vec<Cell> {
        cells.iter().map(|cell| lines(&[cell])).collect()
    }

    #[test]
    fn the_implicit_header_is_the_first_row_however_the_cells_are_spread_over_the_lines() {
        assert_eq!(
            header_and_rows(&["|a |b |c |d", "", "|e |f"]),
            (
                Some(row(&["a", "b"])),
                vec![row(&["c", "d"]), row(&["e", "f"])]
            )
        );
        assert_eq!(
            header_and_rows(&["|a |b |c", "", "|d"]),
            (Some(row(&["a", "b"])), vec![row(&["c", "d"])])
        );
        assert_eq!(
            header_and_rows(&["|a", "", "|b |e |f"]),
            (Some(row(&["a", "b"])), vec![row(&["e", "f"])])
        );
        assert_eq!(
            header_and_rows(&["|a |b", ""]),
            (Some(row(&["a", "b"])), vec![])
        );
        for gap in [
            vec![""],
            vec!["", ""],
            vec!["  "],
            vec!["// a comment", ""],
            vec!["", "// a comment"],
        ] {
            let mut content = vec!["|a |b"];
            content.extend(&gap);
            content.push("|c |d");
            assert_eq!(
                header_and_rows(&content),
                (Some(row(&["a", "b"])), vec![row(&["c", "d"])]),
                "{gap:?}"
            );
        }
        for next in ["  |c |d", "\t|c |d", "d|c |d", "^.^|c |d"] {
            assert_eq!(
                header_and_rows(&["|a |b", "", next]),
                (Some(row(&["a", "b"])), vec![row(&["c", "d"])]),
                "{next:?}"
            );
        }
    }

    #[test]
    fn a_first_line_that_no_empty_line_follows_or_whose_cell_goes_on_is_no_header() {
        for content in [
            vec!["|a", "|b", "", "|c |d"],
            vec!["|a |b", "|c |d", ""],
            vec!["|a |b", "// a comment", "|c |d"],
            vec!["", "|a |b", "", "|c |d"],
            vec!["  ", "|a |b", "", "|c |d"],
        ] {
            assert_eq!(
                header_and_rows(&content),
                (None, vec![row(&["a", "b"]), row(&["c", "d"])]),
                "{content:?}"
            );
        }
        for next in ["more of b", "x |c |d", "x ||d", "x | |d"] {
            let (header, rows) = header_and_rows(&["|a |b", "", next, "|c |d"]);
            assert_eq!(header, None, "{next:?}");
            assert_eq!(rows[0][0], lines(&["a"]), "{next:?}");
            assert!(matches!(rows[0][1], Cell::Unsupported(_)), "{next:?}");
        }
    }

    #[test]
    fn column_specifications_count_multiplied_columns() {
        assert_eq!(column_count("59%,28%,13%"), Some(3));
        assert_eq!(column_count("<35,<23"), Some(2));
        assert_eq!(column_count("3*,2"), Some(4));
        assert_eq!(column_count("1, 2 ,3"), Some(3));
        assert_eq!(column_count(">.^1,.>3,^~,2*<.>20%"), Some(5));
        assert_eq!(column_count("<.,^.2,2*>.,1"), Some(5));
        assert_eq!(column_count("1,<.,2"), Some(3));
        assert_eq!(
            column_count("1,2a"),
            None,
            "a column style changes how its cells are read"
        );
        assert_eq!(column_count("3*a"), None);
        assert_eq!(column_count("<1,^.^2l"), None);
        assert_eq!(column_count("1,<.a"), None);
    }

    #[test]
    fn a_column_specification_is_what_the_pattern_of_asciidoctor_matches() {
        let pattern = regex::Regex::new(
            r"^(?:(\d+)\*)?([<^>](?:\.[<^>]?)?|(?:[<^>]?\.)?[<^>])?(\d+%?|~)?([a-z])?$",
        )
        .expect("the pattern of a column specification");
        let alphabet = ['0', '2', '*', '<', '^', '>', '.', '%', '~', 'a', 'A'];
        let mut records = vec![String::new()];
        let mut longest = records.clone();
        for _ in 0..5 {
            longest = longest
                .iter()
                .flat_map(|record| alphabet.iter().map(move |c| format!("{record}{c}")))
                .collect();
            records.extend(longest.iter().cloned());
        }
        for record in &records {
            let matched = pattern.captures(record).map(|specifier| ColumnSpec {
                columns: Some(
                    specifier
                        .get(1)
                        .map_or(1, |count| count.as_str().parse().expect("a small count")),
                ),
                styled: specifier.get(4).is_some(),
            });
            assert_eq!(column_spec(record), matched, "{record:?}");
        }
    }

    #[test]
    fn more_columns_than_can_be_counted_refuse_the_table() {
        for cols in [
            "99999999999999999999999999",
            "99999999999999999999999999*",
            "1,99999999999999999999999999*,2",
            "1,99999999999999999999999999*a",
            "18446744073709551615*,1",
        ] {
            assert_eq!(column_count(cols), None, "{cols:?}");
            let text = format!("[cols=\"{cols}\"]\n|===\n|a |b\n|===");
            assert_eq!(read(&text), None, "{cols:?}");
        }
        assert_eq!(column_count("1,99999999999999999999999999,2"), Some(3));
    }

    #[test]
    fn without_column_widths_the_first_row_ends_where_a_line_starts_with_a_cell() {
        let rows = |content: &[&str]| {
            let mut text = vec!["|==="];
            text.extend(content);
            text.push("|===");
            table(&text).rows
        };
        assert_eq!(
            rows(&["|a |b", "x |c", "|d |e |f"]),
            vec![
                vec![lines(&["a"]), lines(&["b\nx"]), lines(&["c"])],
                row(&["d", "e", "f"])
            ]
        );
        assert_eq!(
            rows(&["|a |b", "x |c |d", "|e |f |g |h"]),
            vec![
                vec![
                    lines(&["a"]),
                    lines(&["b\nx"]),
                    lines(&["c"]),
                    lines(&["d"])
                ],
                row(&["e", "f", "g", "h"])
            ]
        );
        assert_eq!(
            rows(&["|a |b", "more of b", "  |c |d"]),
            vec![
                vec![lines(&["a"]), lines(&["b\nmore of b"])],
                row(&["c", "d"])
            ]
        );
        assert_eq!(
            rows(&["|a", "|b", "m|c"]),
            vec![
                row(&["a"]),
                row(&["b"]),
                vec![Cell::Unsupported("c".to_string())]
            ]
        );
        assert_eq!(
            rows(&["", "|a |b", "|c |d"]),
            vec![row(&["a", "b"]), row(&["c", "d"])]
        );
        assert_eq!(read("|===\n|a |b\nx |c\n|d |e\n|==="), None);
    }

    #[test]
    fn column_specifications_are_separated_by_commas_or_else_by_semicolons() {
        assert_eq!(column_count("2;1"), Some(2));
        assert_eq!(column_count("2;1;3*"), Some(5));
        assert_eq!(column_count("1;2,3"), Some(1));
        assert_eq!(column_count("1,2;3,4"), Some(2));
        assert_eq!(column_count("1;2a,3"), Some(1));
    }

    #[test]
    fn an_empty_column_specification_is_a_column_and_one_that_is_none_is_passed_over() {
        assert_eq!(column_count("1,,2"), Some(3));
        assert_eq!(column_count("1,"), Some(2));
        assert_eq!(column_count(","), Some(2));
        assert_eq!(column_count(";"), Some(2));
        for (cols, columns) in [
            ("*", 0),
            ("1,*", 1),
            ("x*,1", 1),
            ("1,1.5,2", 2),
            ("1,%,2", 2),
            ("1,.,2", 2),
            ("1,..,2", 2),
            ("1,<..,2", 2),
            ("1,2*3*,2", 2),
            ("1,2A,2", 2),
            ("1,2ab,2", 2),
            ("1,-1,2", 2),
            ("1,+2*,2", 2),
            ("1,-2*,2", 2),
        ] {
            assert_eq!(column_count(cols), Some(columns), "{cols:?}");
        }
    }

    #[test]
    fn columns_multiplied_by_zero_do_not_count_and_no_columns_leave_the_count_to_the_first_line() {
        assert_eq!(column_count("0*"), Some(0));
        assert_eq!(column_count("0*,1"), Some(1));
        assert_eq!(column_count("2*,0*"), Some(2));
        assert_eq!(column_count("0,0"), Some(2));
        assert_eq!(column_count(""), Some(0));
        assert_eq!(column_count("  "), Some(0));
        for cols in ["0*", "0", "", "*", "0*;0*"] {
            let unspecified = table(&[
                &format!("[cols=\"{cols}\"]"),
                "|===",
                "|a |b |c",
                "|d |e |f",
                "|===",
            ]);
            assert_eq!(
                unspecified.rows,
                vec![row(&["a", "b", "c"]), row(&["d", "e", "f"])],
                "{cols:?}"
            );
        }
        let one_column = table(&["[cols=\"0*,1\"]", "|===", "|a |b", "|==="]);
        assert_eq!(one_column.rows, vec![row(&["a"]), row(&["b"])]);
    }

    #[test]
    fn tables_that_cannot_be_understood_are_refused() {
        let spanning = [
            "[cols=\"1,1\",options=\"header\"]",
            "|====",
            "|Mode |Result",
            "2+|ename:VK_A",
            "|====",
        ];
        assert_eq!(read(&spanning.join("\n")), None);
        for specifier in ["2+", ".2+", "2.3+", "3*", "2+a"] {
            let text = format!("[cols=\"1,1\"]\n|====\n|ename:VK_A {specifier}|one\n|====");
            assert_eq!(read(&text), None, "{specifier}");
        }
        let uneven = [
            "[cols=\"1,1\",options=\"header\"]",
            "|====",
            "|Mode |Result",
            "|ename:VK_A",
            "|====",
        ];
        assert_eq!(read(&uneven.join("\n")), None);
        let text_before_the_first_cell = ["|====", "text |ename:VK_A", "|===="];
        assert_eq!(read(&text_before_the_first_cell.join("\n")), None);
        let unterminated = ["|====", "|ename:VK_A"];
        assert_eq!(read(&unterminated.join("\n")), None);
    }

    #[test]
    fn tables_with_a_footer_or_styled_columns_are_refused() {
        let footer = [
            "[options=\"header,footer\"]",
            "|====",
            "|Mode |Result",
            "|ename:VK_A |one",
            "|ename:VK_B |total",
            "|====",
        ];
        assert_eq!(read(&footer.join("\n")), None);
        let styled = [
            "[cols=\"1,1a\",options=\"header\"]",
            "|====",
            "|Mode |Result",
            "|ename:VK_A |",
            "[latexmath]",
            "++++",
            "x",
            "++++",
            "|====",
        ];
        assert_eq!(read(&styled.join("\n")), None);
    }

    #[test]
    fn asciidoc_cells_with_ordered_lists_or_nested_tables_are_unsupported() {
        let table = table(&[
            "[cols=\"1,1\",options=\"header\"]",
            "|====",
            "|Mode |Result",
            "|ename:VK_A a|",
            "1. first",
            "2. second",
            "|ename:VK_B a|",
            "!===",
            "!x !y",
            "!===",
            "|ename:VK_C a|plain text",
            "|====",
        ]);
        assert!(matches!(table.rows[0][1], Cell::Unsupported(_)));
        assert!(matches!(table.rows[1][1], Cell::Unsupported(_)));
        assert_eq!(table.rows[2][1], lines(&["plain text"]));
    }

    #[test]
    fn a_single_number_of_columns_spreads_the_columns_equally() {
        assert_eq!(column_count("3"), Some(3));
        assert_eq!(column_count(" 2 "), Some(2));
        assert_eq!(column_count("0"), Some(0));
        assert_eq!(column_count("03"), Some(1));
        assert_eq!(column_count("007"), Some(1));
        let one_column = table(&["[cols=\"03\"]", "|===", "|a|b", "|==="]);
        assert_eq!(
            one_column.rows,
            vec![vec![lines(&["a"])], vec![lines(&["b"])]]
        );
        let unspecified = table(&["[cols=\"0\"]", "|===", "|a|b", "|c|d", "|==="]);
        assert_eq!(
            unspecified.rows,
            vec![
                vec![lines(&["a"]), lines(&["b"])],
                vec![lines(&["c"]), lines(&["d"])]
            ]
        );
        let table = table(&[
            "[cols=\"2\",options=\"header\"]",
            "|===",
            "|h1|h2",
            "|a|b",
            "|===",
        ]);
        assert_eq!(table.header, Some(vec![lines(&["h1"]), lines(&["h2"])]));
        assert_eq!(table.rows, vec![vec![lines(&["a"]), lines(&["b"])]]);
    }

    #[test]
    fn a_one_character_cell_between_separators_is_content_not_a_specifier() {
        let letters = table(&["|===", "|a|b|c", "|d|e|f", "|==="]);
        assert_eq!(
            letters.rows,
            vec![
                vec![lines(&["a"]), lines(&["b"]), lines(&["c"])],
                vec![lines(&["d"]), lines(&["e"]), lines(&["f"])],
            ]
        );
        let specifier_like = table(&["[cols=\"1,1,1\"]", "|===", "|x |s|^", "|m|<.^|.", "|==="]);
        assert_eq!(
            specifier_like.rows,
            vec![
                vec![lines(&["x"]), lines(&["s"]), lines(&["^"])],
                vec![lines(&["m"]), lines(&["<.^"]), lines(&["."])],
            ]
        );
    }

    #[test]
    fn specifiers_after_a_space_or_at_the_start_of_a_line_apply_to_the_next_cell() {
        let aligned = table(&[
            "[cols=\"1,1,1\"]",
            "|===",
            "|ename:VK_A ^|centered >.^d|bottom",
            "^.|top .>|middle <.<|left",
            "|===",
        ]);
        assert_eq!(
            aligned.rows,
            vec![
                vec![
                    lines(&["ename:VK_A"]),
                    lines(&["centered"]),
                    lines(&["bottom"])
                ],
                vec![lines(&["top"]), lines(&["middle"]), lines(&["left"])],
            ]
        );
        let styled = table(&[
            "[cols=\"1,1\"]",
            "|===",
            "|ename:VK_A x|unknown style",
            "|===",
        ]);
        assert!(matches!(styled.rows[0][1], Cell::Unsupported(_)));
    }

    #[test]
    fn cell_specifiers_follow_the_asciidoctor_grammar() {
        let spec = |factor: Option<char>, style| {
            Some(CellSpec {
                spans: factor == Some('+'),
                repeats: factor == Some('*'),
                style,
            })
        };
        assert_eq!(cell_spec("a"), spec(None, Some('a')));
        assert_eq!(cell_spec("^"), spec(None, None));
        assert_eq!(cell_spec("^."), spec(None, None));
        assert_eq!(cell_spec(".^"), spec(None, None));
        assert_eq!(cell_spec("<.>m"), spec(None, Some('m')));
        assert_eq!(cell_spec("2+"), spec(Some('+'), None));
        assert_eq!(cell_spec(".3+"), spec(Some('+'), None));
        assert_eq!(cell_spec("2.+^s"), spec(Some('+'), Some('s')));
        assert_eq!(cell_spec("3*e"), spec(Some('*'), Some('e')));
        assert_eq!(cell_spec("2*"), spec(Some('*'), None));
        for content in ["", ".", "+", "2", "ab", "A", "^^", "<^", ".+", "x2", "*"] {
            assert_eq!(cell_spec(content), None, "{content:?}");
        }
    }

    #[test]
    fn tables_in_other_formats_or_with_other_separators_are_refused() {
        for attributes in [
            "[format=csv]",
            "[format=\"dsv\",options=\"header\"]",
            "[separator=!]",
            "[cols=\"1,1\",separator=\";\"]",
        ] {
            let text = format!("{attributes}\n|===\n|a|b\n|===");
            assert_eq!(read(&text), None, "{attributes}");
        }
        assert!(read("[format=psv]\n|===\n|a|b\n|===").is_some());
    }

    #[derive(Clone, Debug)]
    enum Content {
        Empty,
        Char(char),
        Words(String),
        Wrapped(String, String),
        Broken(String, String),
    }

    impl Content {
        fn expected(&self) -> Cell {
            match self {
                Content::Empty => lines(&[]),
                Content::Char(c) => lines(&[&c.to_string()]),
                Content::Words(words) => lines(&[words]),
                Content::Wrapped(first, second) => lines(&[&format!("{first}\n{second}")]),
                Content::Broken(first, second) => lines(&[first, second]),
            }
        }

        fn source(&self) -> String {
            match self {
                Content::Empty => String::new(),
                Content::Char(c) => c.to_string(),
                Content::Words(words) => words.clone(),
                Content::Wrapped(first, second) => format!("{first}\n{second}"),
                Content::Broken(first, second) => format!("{first} +\n{second}"),
            }
        }

        fn on_one_line(self) -> Self {
            match self {
                Content::Wrapped(first, second) | Content::Broken(first, second) => {
                    Content::Words(format!("{first} {second}"))
                }
                other => other,
            }
        }

        fn spans_lines(&self) -> bool {
            matches!(self, Content::Wrapped(..) | Content::Broken(..))
        }
    }

    fn content() -> impl Strategy<Value = Content> {
        let word = "[a-z]{2,8}";
        prop_oneof![
            Just(Content::Empty),
            proptest::sample::select("abcdehlmsvxz019<^>.*%~=-".chars().collect::<Vec<_>>())
                .prop_map(Content::Char),
            "[a-z]{2,8}( [a-z]{2,8}){0,2}".prop_map(Content::Words),
            (word, word).prop_map(|(a, b)| Content::Wrapped(a, b)),
            (word, word).prop_map(|(a, b)| Content::Broken(a, b)),
        ]
    }

    #[derive(Clone, Copy, Debug)]
    enum Cols {
        Absent,
        Count,
        Ones,
        Widths,
        Multiplied,
        Aligned,
    }

    fn cols_attribute(cols: Cols, columns: usize) -> Option<String> {
        let each =
            |spec: &dyn Fn(usize) -> String| (0..columns).map(spec).collect::<Vec<_>>().join(",");
        match cols {
            Cols::Absent => None,
            Cols::Count => Some(columns.to_string()),
            Cols::Ones => Some(each(&|_| "1".to_string())),
            Cols::Widths => Some(each(&|i| format!("{}%", 10 + i))),
            Cols::Multiplied => Some(format!("{columns}*")),
            Cols::Aligned => Some(each(&|i| ["<1", "^2", ">.^1", ".>3"][i % 4].to_string())),
        }
    }

    #[derive(Debug)]
    struct Generated {
        text: String,
        expected: Table,
    }

    fn generated_table() -> impl Strategy<Value = Generated> {
        (1usize..=4, 1usize..=4).prop_flat_map(|(columns, rows)| {
            (
                proptest::collection::vec(proptest::collection::vec(content(), columns), rows),
                proptest::sample::select(vec![
                    Cols::Absent,
                    Cols::Count,
                    Cols::Ones,
                    Cols::Widths,
                    Cols::Multiplied,
                    Cols::Aligned,
                ]),
                any::<bool>(),
                any::<bool>(),
                proptest::collection::vec(any::<u8>(), 1..32),
            )
                .prop_map(move |(rows, cols, header, title, choices)| {
                    print_table(columns, rows, cols, header, title, &choices)
                })
        })
    }

    fn print_table(
        columns: usize,
        mut rows: Vec<Vec<Content>>,
        cols: Cols,
        header: bool,
        title: bool,
        choices: &[u8],
    ) -> Generated {
        let mut next = 0;
        let mut choose = |range: u8| {
            next += 1;
            choices[next % choices.len()] % range
        };
        let implicit_header = header && choose(2) == 0;
        let first_row_on_one_line = matches!(cols, Cols::Absent) || implicit_header;
        let cells_before_the_gap = match cols {
            Cols::Absent => columns,
            _ => 1 + choose(columns as u8) as usize,
        };
        if first_row_on_one_line {
            rows[0] = std::mem::take(&mut rows[0])
                .into_iter()
                .map(Content::on_one_line)
                .collect();
        }
        let mut text = Vec::<String>::new();
        if title {
            text.push(".Generated Table".to_string());
        }
        let mut attributes = Vec::new();
        if let Some(cols) = cols_attribute(cols, columns) {
            attributes.push(format!("cols=\"{cols}\""));
        }
        if header && !implicit_header {
            attributes.push("options=\"header\"".to_string());
        }
        if !attributes.is_empty() {
            text.push(format!("[{}]", attributes.join(",")));
        }
        let delimiter = ["|===", "|===="][choose(2) as usize];
        text.push(delimiter.to_string());
        for (index, row) in rows.iter().enumerate() {
            let one_line = (index == 0 && first_row_on_one_line)
                || (!row.iter().any(Content::spans_lines) && choose(2) == 0);
            let mut line = String::new();
            for (column, content) in row.iter().enumerate() {
                let leading = choose(2) == 0;
                let mut trailing = choose(2) == 0;
                let last = column + 1 == row.len();
                if one_line && !last && leading && matches!(content, Content::Char(_)) {
                    trailing = true;
                }
                let cell = format!(
                    "|{}{}{}",
                    if leading { " " } else { "" },
                    content.source(),
                    if trailing { " " } else { "" }
                );
                if one_line {
                    line.push_str(&cell);
                } else {
                    text.extend(cell.lines().map(str::to_string));
                }
                if index == 0 && implicit_header && column + 1 == cells_before_the_gap {
                    text.push(std::mem::take(&mut line));
                    text.push(String::new());
                }
            }
            if !line.is_empty() {
                text.push(line);
            }
        }
        text.push(delimiter.to_string());
        let mut expected_rows = rows
            .iter()
            .map(|row| row.iter().map(Content::expected).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        let expected_header = header.then(|| expected_rows.remove(0));
        Generated {
            text: text.join("\n"),
            expected: Table {
                title: title.then(|| "Generated Table".to_string()),
                header: expected_header,
                rows: expected_rows,
            },
        }
    }

    proptest! {
        #![proptest_config(proptest_config(2048))]

        #[test]
        fn generated_tables_read_back_to_their_rows_and_columns(generated in generated_table()) {
            prop_assert_eq!(
                read(&generated.text),
                Some(generated.expected),
                "reading\n{}", generated.text
            );
        }
    }

    #[test]
    fn empty_lines_before_the_first_cell_are_skipped_and_text_there_is_refused() {
        let row = vec![lines(&["a"]), lines(&["b"])];
        for blank in ["", "  ", "\t"] {
            let text = format!("|===\n{blank}\n{blank}\n|a |b\n|===");
            assert_eq!(
                read(&text).map(|table| table.rows),
                Some(vec![row.clone()]),
                "{text:?}"
            );
        }
        for stray in ["stray", " x", "a b c"] {
            let text = format!("|===\n{stray}\n|a |b\n|===");
            assert_eq!(read(&text), None, "{text:?}");
        }
    }

    #[test]
    fn a_table_is_delimited_by_a_bar_and_three_or_more_equals_signs() {
        for delimiter in ["|===", "|====", "|=======", "|===  "] {
            let text = format!("{delimiter}\n|a\n{delimiter}");
            assert_eq!(
                read(&text).map(|table| table.rows),
                Some(vec![vec![lines(&["a"])]]),
                "{delimiter:?}"
            );
        }
        for other in [
            "|==", "|=", "|", "====", "=====", "|abc", "|==x", "x|===", "!===",
        ] {
            let text = format!("{other}\n|a\n{other}");
            assert_eq!(read(&text), None, "{other:?}");
        }
    }

    #[test]
    fn the_header_option_is_read_from_its_long_and_short_forms_only() {
        let rows = |attributes: &str| {
            let table = table(&[attributes, "|===", "|a |b", "|c |d", "|==="]);
            (table.header.is_some(), table.rows.len())
        };
        for with_header in [
            "[options=\"header\"]",
            "[opts=\"header\"]",
            "[opts=header]",
            "[%header]",
            "[%header,cols=\"1,1\"]",
            "[cols=\"1,1\",%header%autowidth]",
            "[%autowidth%header]",
        ] {
            assert_eq!(rows(with_header), (true, 1), "{with_header}");
        }
        for without_header in [
            "[header]",
            "[cols=\"1,1\"]",
            "[%autowidth]",
            "[%noheader]",
            "[options=\"noheader\"]",
            "[role=\"header\"]",
            "[headers]",
        ] {
            assert_eq!(rows(without_header), (false, 2), "{without_header}");
        }
    }

    #[test]
    fn asciidoc_cells_keep_lines_of_text_and_refuse_block_attributes() {
        let cell = |content: &[&str]| {
            let mut text = vec!["[cols=\"1,1\"]", "|===", "|ename:VK_A a|"];
            text.extend(content);
            text.push("|===");
            table(&text).rows[0][1].clone()
        };
        for kept in [
            "[eq]#x# and more",
            "[[anchor]]",
            "[[anchor]]text",
            "text [x]",
            "2 planes",
            "2x.",
            "a. b",
        ] {
            assert_eq!(cell(&[kept]), lines(&[kept]), "{kept}");
        }
        for block in [
            "[source,c]",
            "[NOTE]",
            "[x]",
            "1. first",
            "12. twelfth",
            ". first",
            "include::file.adoc[]",
            "image::picture.svg[]",
            "++++",
            "....",
        ] {
            assert!(
                matches!(cell(&[block, "text"]), Cell::Unsupported(_)),
                "{block}"
            );
        }
        assert!(
            matches!(cell(&["text", "++++", "x", "++++"]), Cell::Unsupported(_)),
            "a passthrough block that no `[latexmath]` line introduces"
        );
        assert_eq!(
            cell(&["[latexmath]", "++++", "x +", " y", "++++", "text"]),
            lines(&["latexmath:[x + y]\ntext"])
        );
    }

    #[test]
    fn cells_with_other_styles_or_several_paragraphs_are_unsupported() {
        let table = table(&[
            "[cols=\"1,1\",options=\"header\"]",
            "|====",
            "|Mode |Result",
            "|ename:VK_A m|code",
            "|ename:VK_B |one",
            "",
            "two",
            "|====",
        ]);
        assert!(matches!(table.rows[0][1], Cell::Unsupported(_)));
        assert!(matches!(table.rows[1][1], Cell::Unsupported(_)));
    }
}
