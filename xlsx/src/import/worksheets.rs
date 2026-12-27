#![allow(clippy::unwrap_used)]

use ironcalc_base::expressions::parser::{
    new_parser_english, static_analysis::add_implicit_intersection,
};
use std::{
    collections::HashMap,
    io::Read,
    num::ParseIntError,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use ironcalc_base::{
    expressions::{
        parser::{stringify::to_rc_format, DefinedNameS},
        token::{get_error_by_english_name, Error},
        types::CellReferenceRC,
        utils::{column_to_number, parse_reference_a1},
    },
    types::{
        ArrayKind, Cell, Col, Color, Comment, DefinedName, Dxf, FormulaValue, Row, RowCells,
        SheetData, SheetState, SpillValue, Table, Theme, Worksheet, WorksheetView,
    },
};
use roxmltree::Node;
use thiserror::Error;

use crate::error::XlsxError;

use super::{
    conditional_formatting::load_conditional_formatting,
    shared_strings::decode_xlsx_escapes,
    tables::load_table,
    util::{get_attribute, get_bool_false, get_color, get_number},
};

pub(crate) struct Sheet {
    pub(crate) name: String,
    pub(crate) sheet_id: u32,
    pub(crate) id: String,
    pub(crate) state: SheetState,
}

pub(crate) struct WorkbookXML {
    pub(crate) worksheets: Vec<Sheet>,
    pub(crate) defined_names: Vec<DefinedName>,
}

pub(crate) struct Relationship {
    pub(crate) target: String,
    pub(crate) rel_type: String,
}

impl WorkbookXML {
    fn get_defined_names_with_scope(&self) -> Vec<DefinedNameS> {
        let sheet_id_index: Vec<u32> = self.worksheets.iter().map(|s| s.sheet_id).collect();

        let defined_names = self
            .defined_names
            .iter()
            .map(|dn| {
                let index = dn
                    .sheet_id
                    .and_then(|sheet_id| {
                        // returns an Option<usize>
                        sheet_id_index.iter().position(|&x| x == sheet_id)
                    })
                    // convert Option<usize> to Option<u32>
                    .map(|pos| pos as u32);
                (dn.name.clone(), index, dn.formula.clone())
            })
            .collect::<Vec<_>>();
        defined_names
    }
}

fn parse_cell_reference(cell: &str) -> Result<(i32, i32), String> {
    if let Some(r) = parse_reference_a1(cell) {
        Ok((r.row, r.column))
    } else {
        Err(format!("Invalid cell reference: '{cell}'"))
    }
}

fn parse_range(range: &str) -> Result<(i32, i32, i32, i32), String> {
    let parts: Vec<&str> = range.split(':').collect();
    if parts.len() == 1 {
        if let Some(r) = parse_reference_a1(parts[0]) {
            Ok((r.row, r.column, r.row, r.column))
        } else {
            Err(format!("Invalid range: '{range}'"))
        }
    } else if parts.len() == 2 {
        match (parse_reference_a1(parts[0]), parse_reference_a1(parts[1])) {
            (Some(left), Some(right)) => Ok((left.row, left.column, right.row, right.column)),
            _ => Err(format!("Invalid range: '{range}'")),
        }
    } else {
        Err(format!("Invalid range: '{range}'"))
    }
}

#[cfg(test)]
mod test {
    use crate::import::worksheets::parse_range;

    #[test]
    fn test_parse_range() {
        assert!(parse_range("3Aw").is_err());
        assert_eq!(parse_range("A1"), Ok((1, 1, 1, 1)));
        assert_eq!(parse_range("B5:C6"), Ok((5, 2, 6, 3)));
        assert!(parse_range("A1:A2:A3").is_err());
        assert!(parse_range("A1:34").is_err());
        assert!(parse_range("A").is_err());
        assert!(parse_range("12").is_err());
    }
}

fn load_dimension(ws: Node) -> String {
    // <dimension ref="A1:O18"/>
    let application_nodes = ws
        .children()
        .filter(|n| n.has_tag_name("dimension"))
        .collect::<Vec<Node>>();
    if application_nodes.len() == 1 {
        application_nodes[0]
            .attribute("ref")
            .unwrap_or("A1")
            .to_string()
    } else {
        "A1".to_string()
    }
}

fn load_columns(ws: Node) -> Result<Vec<Col>, XlsxError> {
    // cols
    // <cols>
    //     <col min="5" max="5" width="38.26953125" customWidth="1"/>
    //     <col min="6" max="6" width="9.1796875" style="1"/>
    //     <col min="8" max="8" width="4" customWidth="1"/>
    // </cols>
    let mut cols = Vec::new();
    let columns = ws
        .children()
        .filter(|n| n.has_tag_name("cols"))
        .collect::<Vec<Node>>();
    if columns.len() == 1 {
        for col in columns[0].children().filter(|n| n.is_element()) {
            let min = get_attribute(&col, "min")?;
            let min = min.parse::<i32>()?;
            let max = get_attribute(&col, "max")?;
            let max = max.parse::<i32>()?;
            let width = get_attribute(&col, "width")?;
            let width = width.parse::<f64>()?;
            let custom_width = get_bool_false(col, "customWidth");
            let hidden = get_bool_false(col, "hidden");
            let style = col
                .attribute("style")
                .map(|s| s.parse::<i32>().unwrap_or(0));
            cols.push(Col {
                min,
                max,
                width,
                custom_width,
                style,
                hidden,
            })
        }
    }
    Ok(cols)
}

fn load_merge_cells(ws: Node) -> Result<Vec<String>, XlsxError> {
    // 18.3.1.55 Merge Cells
    // <mergeCells count="1">
    //    <mergeCell ref="K7:L10"/>
    // </mergeCells>
    let mut merge_cells = Vec::new();
    let merge_cells_nodes = ws
        .children()
        .filter(|n| n.has_tag_name("mergeCells"))
        .collect::<Vec<Node>>();
    if merge_cells_nodes.len() == 1 {
        for merge_cell in merge_cells_nodes[0].children().filter(|n| n.is_element()) {
            let reference = get_attribute(&merge_cell, "ref")?.to_string();
            merge_cells.push(reference);
        }
    }
    Ok(merge_cells)
}

fn load_sheet_color(ws: Node, theme: &Theme) -> Result<Color, XlsxError> {
    // <sheetPr>
    //     <tabColor theme="5" tint="-0.249977111117893"/>
    // </sheetPr>
    let mut color = Color::None;
    let sheet_pr = ws
        .children()
        .filter(|n| n.has_tag_name("sheetPr"))
        .collect::<Vec<Node>>();
    if sheet_pr.len() == 1 {
        let tabs = sheet_pr[0]
            .children()
            .filter(|n| n.has_tag_name("tabColor"))
            .collect::<Vec<Node>>();
        if tabs.len() == 1 {
            color = get_color(tabs[0], theme)?;
        }
    }
    Ok(color)
}

fn load_comments<R: Read + std::io::Seek>(
    archive: &mut zip::read::ZipArchive<R>,
    path: &str,
) -> Result<Vec<Comment>, XlsxError> {
    let mut comments = Vec::new();
    let mut file = archive.by_name(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let doc = roxmltree::Document::parse(&text)?;
    let ws = doc
        .root()
        .first_child()
        .ok_or_else(|| XlsxError::Xml("Corrupt XML structure".to_string()))?;
    let comment_list = ws
        .children()
        .filter(|n| n.has_tag_name("commentList"))
        .collect::<Vec<Node>>();
    if comment_list.len() == 1 {
        for comment in comment_list[0].children().filter(|n| n.is_element()) {
            let text = comment
                .descendants()
                .filter(|n| n.has_tag_name("t"))
                .map(|n| n.text().unwrap().to_string())
                .collect::<Vec<String>>()
                .join("");
            let cell_ref = get_attribute(&comment, "ref")?.to_string();
            // TODO: Read author_name from the list of authors
            let author_name = "".to_string();
            comments.push(Comment {
                text,
                author_name,
                author_id: None,
                cell_ref,
            });
        }
    }

    Ok(comments)
}

#[derive(Error, Debug, PartialEq)]
enum ParseReferenceError {
    #[error("RowError: {0}")]
    RowError(ParseIntError),
    #[error("ColumnError: {0}")]
    ColumnError(String),
}

// This parses Sheet1!AS23 into sheet, column and row
// FIXME: This is buggy. Does not check that is a valid sheet name
// There is a similar named function in ironcalc_base. We probably should fix both at the same time.
// NB: Maybe use regexes for this?
fn parse_reference(s: &str) -> Result<CellReferenceRC, ParseReferenceError> {
    let mut sheet_name = "".to_string();
    let mut column = "".to_string();
    let mut row = "".to_string();
    let mut state = "sheet"; // "sheet", "col", "row"
    for ch in s.chars() {
        match state {
            "sheet" => {
                if ch == '!' {
                    state = "col"
                } else {
                    sheet_name.push(ch);
                }
            }
            "col" => {
                if ch.is_ascii_alphabetic() {
                    column.push(ch);
                } else {
                    state = "row";
                    row.push(ch);
                }
            }
            _ => {
                row.push(ch);
            }
        }
    }
    Ok(CellReferenceRC {
        sheet: sheet_name,
        row: row.parse::<i32>().map_err(ParseReferenceError::RowError)?,
        column: column_to_number(&column).map_err(ParseReferenceError::ColumnError)?,
    })
}

fn from_a1_to_rc(
    formula: String,
    worksheets: &[String],
    context: String,
    tables: HashMap<String, Table>,
    defined_names: Vec<DefinedNameS>,
    is_array_formula: bool,
) -> Result<String, XlsxError> {
    let mut parser = new_parser_english(worksheets.to_owned(), defined_names, tables);
    let cell_reference =
        parse_reference(&context).map_err(|error| XlsxError::Xml(error.to_string()))?;
    let mut t = parser.parse(&formula, &cell_reference);
    if !is_array_formula {
        add_implicit_intersection(&mut t, true);
    }

    Ok(to_rc_format(&t))
}

fn get_formula_index(formula: &str, shared_formulas: &[String]) -> Option<i32> {
    for (index, f) in shared_formulas.iter().enumerate() {
        if f == formula {
            return Some(index as i32);
        }
    }
    None
}

enum CellArrayKind {
    None,
    DynamicArray(i32, i32),
    ArrayFormula(i32, i32),
}

/// Finds or adds strings in the workbook's shared-strings table while the sheets load.
///
/// Inline strings (`t="inlineStr"`) and formula string results (`t="str"`) are stored as shared
/// strings, so each such cell has to find its text in the table or append it. Scanning the table
/// for every cell made the load quadratic in the number of distinct texts (a sheet of a few
/// hundred thousand inline-string cells took over a minute). This keeps a text -> index map
/// instead. The map is built on first use, so workbooks with neither kind of cell pay nothing.
pub(super) struct SharedStringIndex {
    by_text: Option<HashMap<String, usize>>,
    /// Added to every index handed out: `0` for the table of the workbook. See
    /// [`SharedStringIndex::counting_from`].
    first_index: usize,
    /// The highest index by which a cell of the file named a shared string itself (`t="s"`).
    highest_named: Option<i64>,
}

impl SharedStringIndex {
    pub(super) fn new() -> Self {
        SharedStringIndex {
            by_text: None,
            first_index: 0,
            highest_named: None,
        }
    }

    /// An index for a table kept on the side, whose strings will later be entered in the
    /// workbook's table: the first of them is handed out as `first_index`, the next as
    /// `first_index + 1`, and so on, so that they can be told from the indices of strings the
    /// workbook's table already has (see `read_rows_on_threads`).
    fn counting_from(first_index: usize) -> Self {
        SharedStringIndex {
            by_text: None,
            first_index,
            highest_named: None,
        }
    }

    /// The index of `text` in `shared_strings`, appending it when it is not there yet. Like the
    /// scan it replaces, a text the table already holds more than once resolves to its first
    /// entry. Every append to `shared_strings` during the load must go through here.
    fn intern(&mut self, shared_strings: &mut Vec<String>, text: &str) -> usize {
        if let Some(&index) = self.by_text(shared_strings).get(text) {
            return self.first_index + index;
        }
        self.intern_owned(shared_strings, text.to_string())
    }

    /// [`SharedStringIndex::intern`] for a text that can be given away.
    fn intern_owned(&mut self, shared_strings: &mut Vec<String>, text: String) -> usize {
        let first_index = self.first_index;
        let by_text = self.by_text(shared_strings);
        if let Some(&index) = by_text.get(text.as_str()) {
            return first_index + index;
        }
        let index = shared_strings.len();
        by_text.insert(text.clone(), index);
        shared_strings.push(text);
        first_index + index
    }

    /// The text -> place map of `shared_strings`, built on first use.
    fn by_text(&mut self, shared_strings: &[String]) -> &mut HashMap<String, usize> {
        self.by_text.get_or_insert_with(|| {
            let mut by_text = HashMap::with_capacity(shared_strings.len());
            for (index, existing) in shared_strings.iter().enumerate() {
                by_text.entry(existing.clone()).or_insert(index);
            }
            by_text
        })
    }

    /// Notes that a cell of the file named the shared string `index` itself.
    fn named_by_a_cell(&mut self, index: i32) {
        let index = i64::from(index);
        if self.highest_named.is_none_or(|highest| index > highest) {
            self.highest_named = Some(index);
        }
    }

    /// Drops the map, to be built again from the table on the next use. For when strings were
    /// taken back out of the table (a sheet load that was abandoned and is started over).
    fn forget(&mut self) {
        self.by_text = None;
    }
}

// FIXME
#[allow(clippy::too_many_arguments)]
fn get_cell_from_excel(
    cell_value: Option<&str>,
    value_metadata: Option<&str>,
    cell_type: &str,
    cell_style: i32,
    formula_index: i32,
    sheet_name: &str,
    cell_ref: &str,
    shared_strings: &mut Vec<String>,
    string_index: &mut SharedStringIndex,
    rich_text_inline: Option<String>,
    anchor_cell: Option<(i32, i32)>,
    array_kind: CellArrayKind,
) -> Cell {
    // Possible cell types:
    // 18.18.11 ST_CellType (Cell Type)
    //   b (Boolean)
    //   d (Date)
    //   e (Error)
    //   inlineStr (Inline String)
    //   n (Number)
    //   s (Shared String)
    //   str (String)

    if formula_index == -1 {
        match cell_type {
            "b" => {
                if let Some(anchor) = anchor_cell {
                    Cell::SpillCell {
                        v: SpillValue::Boolean(cell_value == Some("1")),
                        s: cell_style,
                        a: anchor,
                    }
                } else {
                    Cell::BooleanCell {
                        v: cell_value == Some("1"),
                        s: cell_style,
                    }
                }
            }
            "n" => {
                if let Some(anchor) = anchor_cell {
                    Cell::SpillCell {
                        v: SpillValue::Number(
                            cell_value.unwrap_or("0").parse::<f64>().unwrap_or(0.0),
                        ),
                        s: cell_style,
                        a: anchor,
                    }
                } else {
                    Cell::NumberCell {
                        v: cell_value.unwrap_or("0").parse::<f64>().unwrap_or(0.0),
                        s: cell_style,
                    }
                }
            }
            "e" => {
                // For compatibility reasons Excel does not put the value #SPILL! but adds it as a metadata
                // Older engines would just import #VALUE!
                let mut error_name = cell_value.unwrap_or("#ERROR!");
                if error_name == "#VALUE!" && value_metadata.is_some() {
                    error_name = match value_metadata {
                        Some("1") => "#CALC!",
                        Some("2") => "#SPILL!",
                        _ => error_name,
                    }
                }
                if let Some(anchor) = anchor_cell {
                    Cell::SpillCell {
                        v: SpillValue::Error(
                            get_error_by_english_name(error_name).unwrap_or(Error::ERROR),
                        ),
                        s: cell_style,
                        a: anchor,
                    }
                } else {
                    Cell::ErrorCell {
                        ei: get_error_by_english_name(error_name).unwrap_or(Error::ERROR),
                        s: cell_style,
                    }
                }
            }
            "s" => {
                let si = cell_value.unwrap_or("0").parse::<i32>().unwrap_or(0);
                string_index.named_by_a_cell(si);
                Cell::SharedString { si, s: cell_style }
            }
            "str" => {
                let s = decode_xlsx_escapes(cell_value.unwrap_or(""));
                let si = string_index.intern(shared_strings, &s) as i32;

                if let Some(anchor) = anchor_cell {
                    Cell::SpillCell {
                        v: SpillValue::Text(s),
                        s: cell_style,
                        a: anchor,
                    }
                } else {
                    Cell::SharedString { si, s: cell_style }
                }
            }
            "d" => {
                // Not implemented
                println!("Invalid type (d) in {sheet_name}!{cell_ref}");
                Cell::ErrorCell {
                    ei: Error::NIMPL,
                    s: cell_style,
                }
            }
            "inlineStr" => {
                let s = rich_text_inline.unwrap_or_default();
                let si = string_index.intern(shared_strings, &s) as i32;

                Cell::SharedString { si, s: cell_style }
            }
            "empty" => Cell::EmptyCell { s: cell_style },
            _ => {
                // error
                println!("Unexpected type ({cell_type}) in {sheet_name}!{cell_ref}");
                Cell::ErrorCell {
                    ei: Error::ERROR,
                    s: cell_style,
                }
            }
        }
    } else {
        let make_cell = |fv: FormulaValue| match array_kind {
            CellArrayKind::None => Cell::CellFormula {
                f: formula_index,
                s: cell_style,
                v: fv,
            },
            CellArrayKind::DynamicArray(width, height) => Cell::ArrayFormula {
                f: formula_index,
                s: cell_style,
                r: (width, height),
                kind: ArrayKind::Dynamic,
                v: fv,
            },
            CellArrayKind::ArrayFormula(width, height) => Cell::ArrayFormula {
                f: formula_index,
                s: cell_style,
                r: (width, height),
                kind: ArrayKind::Cse,
                v: fv,
            },
        };
        match cell_type {
            "b" => make_cell(FormulaValue::Boolean(cell_value == Some("1"))),
            "n" => make_cell(FormulaValue::Number(
                cell_value.unwrap_or("0").parse::<f64>().unwrap_or(0.0),
            )),
            "e" => {
                // For compatibility reasons Excel does not put the value #SPILL! but adds it as a metadata
                // Older engines would just import #VALUE!
                let mut error_name = cell_value.unwrap_or("#ERROR!");
                if error_name == "#VALUE!" && value_metadata.is_some() {
                    error_name = match value_metadata {
                        Some("1") => "#CALC!",
                        Some("2") => "#SPILL!",
                        _ => error_name,
                    }
                }
                make_cell(FormulaValue::Error {
                    ei: get_error_by_english_name(error_name).unwrap_or(Error::ERROR),
                    o: format!("{sheet_name}!{cell_ref}"),
                    m: cell_value.unwrap_or("#ERROR!").to_string(),
                })
            }
            "s" => {
                // Not implemented
                println!("Invalid type (s) in {sheet_name}!{cell_ref}");
                make_cell(FormulaValue::Error {
                    ei: Error::NIMPL,
                    o: format!("{sheet_name}!{cell_ref}"),
                    m: Error::NIMPL.to_string(),
                })
            }
            "str" => {
                // In Excel and in IronCalc all strings in cells result of a formula are *not* shared strings.
                make_cell(FormulaValue::Text(decode_xlsx_escapes(
                    cell_value.unwrap_or(""),
                )))
            }
            "d" => {
                // Not implemented
                println!("Invalid type (d) in {sheet_name}!{cell_ref}");
                make_cell(FormulaValue::Error {
                    ei: Error::NIMPL,
                    o: format!("{sheet_name}!{cell_ref}"),
                    m: Error::NIMPL.to_string(),
                })
            }
            "inlineStr" => {
                // NB: This is untested, I don't know of any engine that uses inline strings in formulas
                make_cell(FormulaValue::Text(
                    rich_text_inline.unwrap_or("".to_string()),
                ))
            }
            _ => {
                // error
                println!("Unexpected type ({cell_type}) in {sheet_name}!{cell_ref}");
                make_cell(FormulaValue::Error {
                    ei: Error::ERROR,
                    o: format!("{sheet_name}!{cell_ref}"),
                    m: Error::ERROR.to_string(),
                })
            }
        }
    }
}

fn load_sheet_rels<R: Read + std::io::Seek>(
    archive: &mut zip::read::ZipArchive<R>,
    path: &str,
    tables: &mut HashMap<String, Table>,
    sheet_name: &str,
) -> Result<Vec<Comment>, XlsxError> {
    // ...xl/worksheets/sheet6.xml -> xl/worksheets/_rels/sheet6.xml.rels
    let mut comments = Vec::new();
    let v: Vec<&str> = path.split("/worksheets/").collect();
    let mut path = v[0].to_string();
    path.push_str("/worksheets/_rels/");
    path.push_str(v[1]);
    path.push_str(".rels");
    let file = archive.by_name(&path);
    if file.is_err() {
        return Ok(comments);
    }
    let mut text = String::new();
    file.unwrap().read_to_string(&mut text)?;
    let doc = roxmltree::Document::parse(&text)?;

    let rels = doc
        .root()
        .first_child()
        .ok_or_else(|| XlsxError::Xml("Corrupt XML structure".to_string()))?
        .children()
        .filter(|n| n.has_tag_name("Relationship"))
        .collect::<Vec<Node>>();
    for rel in rels {
        let t = get_attribute(&rel, "Type")?.to_string();
        if t.ends_with("comments") {
            let mut target = get_attribute(&rel, "Target")?.to_string();
            // Target="../comments1.xlsx"
            target.replace_range(..2, v[0]);
            comments = load_comments(archive, &target)?;
        } else if t.ends_with("table") {
            let mut target = get_attribute(&rel, "Target")?.to_string();

            let path = if let Some(p) = target.strip_prefix('/') {
                p.to_string()
            } else {
                // Target="../table1.xlsx"
                target.replace_range(..2, v[0]);
                target
            };

            let table = load_table(archive, &path, sheet_name)?;
            tables.insert(table.name.clone(), table);
        }
    }
    Ok(comments)
}

struct SheetView {
    is_selected: bool,
    selected_row: i32,
    selected_column: i32,
    frozen_columns: i32,
    frozen_rows: i32,
    range: [i32; 4],
    show_grid_lines: bool,
}

impl Default for SheetView {
    fn default() -> Self {
        Self {
            is_selected: false,
            selected_row: 1,
            selected_column: 1,
            frozen_rows: 0,
            frozen_columns: 0,
            range: [1, 1, 1, 1],
            show_grid_lines: true,
        }
    }
}

fn get_sheet_view(ws: Node) -> SheetView {
    // <sheetViews>
    //   <sheetView workbookViewId="0">
    //     <selection activeCell="E10" sqref="E10"/>
    //   </sheetView>
    // </sheetViews>
    // <sheetFormatPr defaultRowHeight="14.5" x14ac:dyDescent="0.35"/>

    // If we have frozen rows and columns:

    // <sheetView tabSelected="1" workbookViewId="0">
    //   <pane xSplit="3" ySplit="2" topLeftCell="D3" activePane="bottomRight" state="frozen"/>
    //   <selection pane="topRight" activeCell="D1" sqref="D1"/>
    //   <selection pane="bottomLeft" activeCell="A3" sqref="A3"/>
    //   <selection pane="bottomRight" activeCell="K16" sqref="K16"/>
    // </sheetView>

    // 18.18.52 ST_Pane (Pane Types)
    // bottomLeft, bottomRight, topLeft, topRight

    // NB: bottomLeft is used when only rows are frozen, etc
    // IronCalc ignores all those.

    let mut frozen_rows = 0;
    let mut frozen_columns = 0;

    // In IronCalc there can only be one sheetView
    let sheet_views = ws
        .children()
        .filter(|n| n.has_tag_name("sheetViews"))
        .collect::<Vec<Node>>();

    // We are only expecting one `sheetViews` element. Otherwise return a default
    if sheet_views.len() != 1 {
        return SheetView::default();
    }

    let sheet_view = sheet_views[0]
        .children()
        .filter(|n| n.has_tag_name("sheetView"))
        .collect::<Vec<Node>>();

    // We are only expecting one `sheetView` element. Otherwise return a default
    if sheet_view.len() != 1 {
        return SheetView::default();
    }

    let sheet_view = sheet_view[0];
    let is_selected = sheet_view.attribute("tabSelected").unwrap_or("0") == "1";
    let show_grid_lines = sheet_view.attribute("showGridLines").unwrap_or("1") == "1";

    let pane = sheet_view
        .children()
        .filter(|n| n.has_tag_name("pane"))
        .collect::<Vec<Node>>();

    // 18.18.53 ST_PaneState (Pane State)
    // frozen, frozenSplit, split
    if pane.len() == 1 {
        if let Some("frozen") = pane[0].attribute("state") {
            // TODO: Should we assert that topLeft is consistent?
            // let top_left_cell = pane[0].attribute("topLeftCell").unwrap_or("A1").to_string();

            frozen_columns = get_number(pane[0], "xSplit");
            frozen_rows = get_number(pane[0], "ySplit");
        }
    }
    let selections = sheet_view
        .children()
        .filter(|n| n.has_tag_name("selection"))
        .collect::<Vec<Node>>();

    // The `<selection>` element is optional: a sheet view without one still has its frozen panes,
    // its grid lines switch and its tab selection. Only the selection itself falls back to A1.
    let (selected_row, selected_column, row1, column1, row2, column2) = match selections.last() {
        Some(selection) => {
            let active_cell = match selection.attribute("activeCell").map(parse_cell_reference) {
                Some(Ok(s)) => Some(s),
                _ => None,
            };
            let sqref = match selection.attribute("sqref").map(parse_range) {
                Some(Ok(s)) => Some(s),
                _ => None,
            };

            match (active_cell, sqref) {
                (Some(cell), Some(range)) => (cell.0, cell.1, range.0, range.1, range.2, range.3),
                (Some(cell), None) => (cell.0, cell.1, cell.0, cell.1, cell.0, cell.1),
                (None, Some(range)) => (range.0, range.1, range.0, range.1, range.2, range.3),
                _ => (1, 1, 1, 1, 1, 1),
            }
        }
        None => (1, 1, 1, 1, 1, 1),
    };

    SheetView {
        frozen_rows,
        frozen_columns,
        selected_row,
        selected_column,
        is_selected,
        show_grid_lines,
        range: [row1, column1, row2, column2],
    }
}

pub(super) struct SheetSettings {
    pub id: u32,
    pub name: String,
    pub state: SheetState,
    pub comments: Vec<Comment>,
}

/// The size, in bytes of worksheet XML, of the runs of rows a sheet is read in (see
/// [`load_sheet`]). `0` reads every sheet from one DOM of the whole part.
static SHEET_CHUNK_BYTES: AtomicUsize = AtomicUsize::new(256 * 1024);

/// The end tag of the element a run of rows is wrapped in to be parsed on its own.
const ROW_CHUNK_CLOSE: &str = "</sheetData>";

/// A worksheet part's text around the content of its `<sheetData>` element.
struct SheetDataSplit<'a> {
    /// Everything up to and including the `<sheetData …>` start tag.
    before: &'a str,
    /// The content of `<sheetData>`: the rows.
    rows: &'a str,
    /// The `</sheetData>` end tag and everything after it.
    after: &'a str,
}

/// Finds the content of `<sheetData>` in a worksheet part by its tags alone, without parsing.
///
/// `None` when the part does not have the plain shape this looks for (no `<sheetData>`, an empty
/// `<sheetData/>`, a prefixed element name, …). That a `Some` really cut the element is checked
/// by the caller, which parses `before + after` and looks at what it got.
fn split_sheet_data(text: &str) -> Option<SheetDataSplit<'_>> {
    const OPEN: &str = "<sheetData";
    const CLOSE: &str = "</sheetData";
    let bytes = text.as_bytes();
    let is_name_end = |b: u8| matches!(b, b'>' | b' ' | b'\t' | b'\r' | b'\n');

    let open = text.find(OPEN)?;
    let mut i = open + OPEN.len();
    if !is_name_end(*bytes.get(i)?) {
        return None;
    }
    // The end of the start tag: the first `>` that is not inside a quoted attribute value.
    let mut quote: Option<u8> = None;
    let rows_start = loop {
        let b = *bytes.get(i)?;
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => break i + 1,
                _ => {}
            },
        }
        i += 1;
    };
    if bytes[rows_start - 2] == b'/' {
        // `<sheetData/>`: there are no rows
        return None;
    }

    let close = text.rfind(CLOSE)?;
    if close < rows_start || !is_name_end(*bytes.get(close + CLOSE.len())?) {
        return None;
    }
    Some(SheetDataSplit {
        before: &text[..rows_start],
        rows: &text[rows_start..close],
        after: &text[close..],
    })
}

/// The content of `<sheetData>` in runs of whole rows of about `target_bytes` each.
///
/// A run ends right after a `</row>`. The runs are consecutive and together are the whole text.
/// White space after the last row stays with the last run.
struct RowChunks<'a> {
    rest: &'a str,
    target_bytes: usize,
}

impl<'a> RowChunks<'a> {
    fn new(rows: &'a str, target_bytes: usize) -> Self {
        RowChunks {
            rest: rows,
            target_bytes,
        }
    }
}

impl<'a> Iterator for RowChunks<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        const ROW_END: &[u8] = b"</row>";
        if self.rest.is_empty() {
            return None;
        }
        let bytes = self.rest.as_bytes();
        let from = self.target_bytes.min(bytes.len());
        // `</row>` is ASCII, so the byte after it is always a character boundary.
        let mut cut = match bytes[from..]
            .windows(ROW_END.len())
            .position(|window| window == ROW_END)
        {
            Some(at) => from + at + ROW_END.len(),
            None => bytes.len(),
        };
        if bytes[cut..].iter().all(|b| b.is_ascii_whitespace()) {
            cut = bytes.len();
        }
        let (chunk, rest) = self.rest.split_at(cut);
        self.rest = rest;
        Some(chunk)
    }
}

/// The start tag of the element a run of rows is wrapped in to be parsed on its own: a
/// `<sheetData>` that declares every namespace in scope at the real one, so that prefixed names
/// in the rows (`x14ac:dyDescent`, …) resolve as they do in the whole part.
fn row_chunk_open_tag(sheet_data: Node) -> String {
    let mut tag = String::from("<sheetData");
    for namespace in sheet_data.namespaces() {
        let prefix = namespace.name();
        if prefix == Some("xml") {
            // always bound, and may not be declared
            continue;
        }
        let uri = namespace
            .uri()
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        match prefix {
            Some(prefix) => {
                tag.push_str(" xmlns:");
                tag.push_str(prefix);
            }
            None => tag.push_str(" xmlns"),
        }
        tag.push_str("=\"");
        tag.push_str(&uri);
        tag.push('"');
    }
    tag.push('>');
    tag
}

/// Loads one worksheet part.
///
/// The rows of a sheet are most of its XML, and a DOM of them takes several times the size of
/// the text: a 43 MB part (69,000 rows of seven cells) needs a few hundred MB for the moment it
/// is loaded. So the part is read in two steps when it has the usual shape: everything around
/// the rows (dimension, views, columns, merged cells, conditional formatting, …) from a DOM of
/// the part with the content of `<sheetData>` cut out, and the rows themselves from one small
/// DOM per run of rows ([`RowChunks`]). Both steps go through the same code as before
/// ([`parse_sheet`]); only where the row nodes come from differs.
///
/// If the part does not have that shape, or reading it that way fails for any reason, it is
/// read from one DOM of the whole part, as it always was. A cut in the wrong place cannot go
/// unnoticed: the run of rows before it is then not well-formed on its own.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_sheet<R: Read + std::io::Seek>(
    archive: &mut zip::read::ZipArchive<R>,
    path: &str,
    settings: SheetSettings,
    worksheets: &[String],
    tables: &HashMap<String, Table>,
    shared_strings: &mut Vec<String>,
    string_index: &mut SharedStringIndex,
    defined_names: Vec<DefinedNameS>,
    theme: &Theme,
    dxfs: &mut Vec<Dxf>,
) -> Result<(Worksheet, bool), XlsxError> {
    let mut part = archive.by_name(path)?;
    // Room for the whole part at once (it says how big it is), not found by doubling. The size
    // is the file's word, so it is only believed up to a point.
    let mut text = String::with_capacity(part.size().min(1 << 30) as usize);
    part.read_to_string(&mut text)?;
    drop(part);

    let chunk_bytes = SHEET_CHUNK_BYTES.load(Ordering::Relaxed);
    if chunk_bytes != 0 {
        if let Some(split) = split_sheet_data(&text) {
            let shared_strings_len = shared_strings.len();
            let dxfs_len = dxfs.len();
            let around_rows = [split.before, split.after].concat();
            let loaded = parse_sheet(
                &around_rows,
                Some(split.rows),
                chunk_bytes,
                &settings,
                worksheets,
                tables,
                shared_strings,
                string_index,
                &defined_names,
                theme,
                dxfs,
            );
            if loaded.is_ok() {
                return loaded;
            }
            // Leave no trace of the failed attempt, then read the part the plain way.
            shared_strings.truncate(shared_strings_len);
            string_index.forget();
            dxfs.truncate(dxfs_len);
        }
    }
    parse_sheet(
        &text,
        None,
        chunk_bytes,
        &settings,
        worksheets,
        tables,
        shared_strings,
        string_index,
        &defined_names,
        theme,
        dxfs,
    )
}

/// How many threads read the rows of a sheet (see [`read_rows_on_threads`]). `0`, the default,
/// uses the processors of the machine for a sheet with enough rows to be worth it and one
/// thread otherwise; `1` never uses more than the calling thread; a larger number is used as
/// given, whatever the size of the sheet.
static SHEET_ROW_THREADS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
thread_local! {
    /// How many sheets this thread has had read on more than one thread, for the tests.
    static SHEETS_READ_ON_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// With [`SHEET_ROW_THREADS`] at `0`: the size of a sheet's rows, in bytes of XML, from which
/// they are read on more than one thread. Below it, starting the threads costs more than they
/// save.
const ROW_THREADS_MIN_BYTES: usize = 1024 * 1024;

/// With [`SHEET_ROW_THREADS`] at `0`: the most threads used, however many processors there are.
const ROW_THREADS_MAX: usize = 8;

/// The number of threads to read `runs` runs of rows of `rows_bytes` bytes in all with.
fn row_threads(rows_bytes: usize, runs: usize) -> usize {
    let wanted = match SHEET_ROW_THREADS.load(Ordering::Relaxed) {
        0 if rows_bytes < ROW_THREADS_MIN_BYTES => 1,
        0 => std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(ROW_THREADS_MAX),
        given => given,
    };
    wanted.min(runs)
}

/// Reads the `<row>` elements of a sheet into its cells: what [`parse_sheet`] builds from
/// `<sheetData>`, kept apart from it so that the rows can be handed over in several runs, and
/// several runs can be read at the same time (see [`read_rows_on_threads`]).
struct RowReader<'a> {
    sheet_name: &'a str,
    worksheets: &'a [String],
    tables: &'a HashMap<String, Table>,
    defined_names: &'a [DefinedNameS],
    /// Refuse a cell with a formula. What a formula cell becomes depends on the cells read
    /// before it (shared formulas, array ranges), so a run of rows read on its own, out of
    /// order, must not hold any.
    plain_cells_only: bool,
    /// The rows that carry a height, a style or the hidden flag.
    rows: Vec<Row>,
    sheet_data: SheetData,
    shared_formulas: Vec<String>,
    /// Map from the formula index in Excel to the index in IronCalc
    index_map: HashMap<i32, i32>,
    /// Cells part of an array formula
    array_cell: HashMap<(i32, i32), (i32, i32)>,
}

impl<'a> RowReader<'a> {
    fn new(
        sheet_name: &'a str,
        worksheets: &'a [String],
        tables: &'a HashMap<String, Table>,
        defined_names: &'a [DefinedNameS],
    ) -> Self {
        RowReader {
            sheet_name,
            worksheets,
            tables,
            defined_names,
            plain_cells_only: false,
            rows: Vec::new(),
            sheet_data: SheetData::new(),
            shared_formulas: Vec::new(),
            index_map: HashMap::new(),
            array_cell: HashMap::new(),
        }
    }

    /// Reads the `<row>` children of `rows_parent`, after the rows read before.
    ///
    /// Inline strings and formula string results are added to `shared_strings` through
    /// `string_index`.
    fn read_rows(
        &mut self,
        rows_parent: Node,
        shared_strings: &mut Vec<String>,
        string_index: &mut SharedStringIndex,
    ) -> Result<(), XlsxError> {
        let sheet_name = self.sheet_name;
        let worksheets = self.worksheets;
        let tables = self.tables;
        let defined_names = self.defined_names;
        let plain_cells_only = self.plain_cells_only;
        let rows = &mut self.rows;
        let sheet_data = &mut self.sheet_data;
        let shared_formulas = &mut self.shared_formulas;
        let index_map = &mut self.index_map;
        let array_cell = &mut self.array_cell;

        let default_row_height = 14.5;

        for row in rows_parent.children().filter(|n| n.is_element()) {
            // This is the row number 1-indexed
            let mut row_index = match get_attribute(&row, "r") {
                Ok(s) => Some(s.parse::<i32>()?),
                Err(_) => None,
            };
            // `spans` is not used in IronCalc at the moment (it's an optimization)
            // let spans = row.attribute("spans");
            // This is the height of the row
            let has_height_attribute;
            let height = match row.attribute("ht") {
                Some(s) => {
                    has_height_attribute = true;
                    s.parse::<f64>().unwrap_or(default_row_height)
                }
                None => {
                    has_height_attribute = false;
                    default_row_height
                }
            };
            let custom_height = get_bool_false(row, "customHeight");
            // The height of the row is always the visible height of the row
            // If custom_height is false that means the height was calculated automatically:
            // for example because a cell has many lines or a larger font

            let row_style = match row.attribute("s") {
                Some(s) => s.parse::<i32>().unwrap_or(0),
                None => 0,
            };
            let custom_format = get_bool_false(row, "customFormat");
            let hidden = get_bool_false(row, "hidden");

            if let Some(row_index) = row_index {
                if custom_height || custom_format || row_style != 0 || has_height_attribute || hidden {
                    rows.push(Row {
                        r: row_index,
                        height,
                        s: row_style,
                        custom_height,
                        custom_format,
                        hidden,
                    });
                }
            }

            // Unused attributes:
            // * thickBot, thickTop, ph, collapsed, outlineLevel

            let mut data_row =
                RowCells::with_capacity(row.children().filter(|n| n.is_element()).count());

            // 18.3.1.4 c (Cell)
            // Child Elements:
            // * v: Cell value
            // * is: Rich Text Inline
            // * f: Formula
            // Attributes:
            // r: reference. A1 style
            // s: style index
            // t: cell type
            // cm: cell metadata (used for dynamic arrays)
            // vm: value metadata (used for #SPILL! and #CALC! errors)
            // ph: Show Phonetic, unused
            for cell in row.children().filter(|n| n.is_element()) {
                let cell_ref = get_attribute(&cell, "r")?;
                let (r_index, column_index) = parse_cell_reference(cell_ref).map_err(XlsxError::Xml)?;
                // Update the row_index if it was not set before
                if row_index.is_none() {
                    row_index = Some(r_index);
                }

                let value_metadata = cell.attribute("vm");

                // We check the value "v" child.
                let vs: Vec<Node> = cell.children().filter(|n| n.has_tag_name("v")).collect();
                let cell_value = if vs.len() == 1 {
                    Some(vs[0].text().unwrap_or(""))
                } else {
                    None
                };

                // <c r="A1" t="inlineStr">
                //   <is>
                //     <t>Hello, World!</t>
                //   </is>
                // </c>
                let cell_rich_text_nodes: Vec<Node> =
                    cell.children().filter(|n| n.has_tag_name("is")).collect();
                let cell_rich_text = if cell_rich_text_nodes.is_empty() {
                    None
                } else {
                    let texts: Vec<String> = cell_rich_text_nodes[0]
                        .descendants()
                        .filter(|n| n.has_tag_name("t"))
                        .filter_map(|n| n.text())
                        .map(|s| s.to_string())
                        .collect();

                    Some(texts.join(""))
                };

                let cell_metadata = cell.attribute("cm");
                let is_dynamic_array = cell_metadata == Some("1");

                // type, the default type being "n" for number
                // If the cell does not have a value is an empty cell
                let cell_type = match cell.attribute("t") {
                    Some(t) => t,
                    None => {
                        if cell_value.is_none() {
                            "empty"
                        } else {
                            "n"
                        }
                    }
                };

                // style index, the default style is 0
                let cell_style = match cell.attribute("s") {
                    Some(s) => s.parse::<i32>().unwrap_or(0),
                    None => 0,
                };

                // Check for formula
                // In Excel some formulas are shared and some are not, but in IronCalc all formulas are shared
                // A cell with a "non-shared" formula is like:
                // <c r="E3">
                //   <f>C2+1</f>
                //   <v>3</v>
                // </c>
                // A cell with a shared formula will be either an "anchor" cell:
                // <c r="D2">
                //   <f t="shared" ref="D2:D3" si="0">C2+1</f>
                //   <v>3</v>
                // </c>
                // Or a child cell:
                // <c r="D3">
                //   <f t="shared" si="0"/>
                //   <v>4</v>
                // </c>
                // In IronCalc two cells have the same formula iff the R1C1 representation is the same
                // TODO: This algorithm could end up with "repeated" shared formulas
                //       We could solve that with a second transversal.

                // In Excel a volatile spill formula might have an f element in the spilled cells.
                // But it is not a shared formula. For example:
                // <c r="A19" s="3" cm="1">
                //   <f t="array" aca="1" ref="A19:C21" ca="1">_xlfn.RANDARRAY(3,3, 0, 100,TRUE)</f>
                //   <v>52</v>
                // </c>
                // <c r="B19" s="3">
                //   <f ca="1"/>
                //   <v>20</v>
                // </c>
                // <c r="C19" s="3">
                //   <f ca="1"/>
                //   <v>41</v>
                // </c>
                // aca: Always Calculate Array
                // ca: Calculate Always
                // Those are hints Excel uses to always calculate volatiles
                // We do not use those in IronCalc
                let fs: Vec<Node> = cell.children().filter(|n| n.has_tag_name("f")).collect();
                let mut formula_index = -1;
                let mut array_kind = CellArrayKind::None;
                if plain_cells_only && !fs.is_empty() {
                    return Err(XlsxError::Xml(
                        "a formula in rows that are read as plain values".to_string(),
                    ));
                }
                if fs.len() == 1 {
                    // formula types:
                    // 18.18.6 ST_CellFormulaType (Formula Type)
                    // array (Array Formula) Formula is an array formula.
                    // dataTable (Table Formula) Formula is a data table formula.
                    // normal (Normal) Formula is a regular cell formula. (Default)
                    // shared (Shared Formula) Formula is part of a shared formula.
                    let formula_node = fs[0];
                    let mut formula_type = formula_node.attribute("t").unwrap_or("normal");
                    let formula_ref = formula_node.attribute("ref");
                    if formula_node.attribute("ca") == Some("1")
                        && formula_node.text().is_none()
                        && !formula_node.children().any(|n| n.is_element())
                    {
                        // This is a volatile formula that needs to be recalculated at each calculation.
                        // exit the if statement
                        // <f ca="1"/>
                        formula_type = "hint-volatile";
                    }
                    match formula_type {
                        "shared" => {
                            // We have a shared formula
                            let si = get_attribute(&formula_node, "si")?;
                            let si = si.parse::<i32>()?;
                            match formula_ref {
                                Some(_) => {
                                    // It's the anchor cell. We do not use the ref attribute in IronCalc
                                    let formula = formula_node.text().unwrap_or("").to_string();
                                    let context = format!("{sheet_name}!{cell_ref}");
                                    let formula = from_a1_to_rc(
                                        formula,
                                        worksheets,
                                        context,
                                        tables.clone(),
                                        defined_names.to_vec(),
                                        false,
                                    )?;
                                    match index_map.get(&si) {
                                        Some(index) => {
                                            // The index for that formula already exists meaning we bumped into a daughter cell first
                                            // TODO: Worth assert the content is a placeholder?
                                            formula_index = *index;
                                            shared_formulas.insert(formula_index as usize, formula);
                                        }
                                        None => {
                                            // We haven't met any of the daughter cells
                                            match get_formula_index(&formula, &shared_formulas) {
                                                // The formula is already present, use that index
                                                Some(index) => {
                                                    formula_index = index;
                                                }
                                                None => {
                                                    shared_formulas.push(formula);
                                                    formula_index = shared_formulas.len() as i32 - 1;
                                                }
                                            };
                                            index_map.insert(si, formula_index);
                                        }
                                    }
                                }
                                None => {
                                    // It's a daughter cell
                                    match index_map.get(&si) {
                                        Some(index) => {
                                            formula_index = *index;
                                        }
                                        None => {
                                            // Haven't bumped into the anchor cell yet. We insert a placeholder.
                                            // Note that it is perfectly possible that the formula of the anchor cell
                                            // is already in the set of array formulas. This will lead to the above mention duplicity.
                                            // This is not a problem
                                            let placeholder = "".to_string();
                                            shared_formulas.push(placeholder);
                                            formula_index = shared_formulas.len() as i32 - 1;
                                            index_map.insert(si, formula_index);
                                        }
                                    }
                                }
                            }
                        }
                        "dataTable" => {
                            return Err(XlsxError::NotImplemented("data table formulas".to_string()));
                        }
                        "array" => {
                            let range = match formula_ref {
                                Some(r) => r,
                                None => {
                                    return Err(XlsxError::Xml(
                                        "Array formulas must have a ref attribute".to_string(),
                                    ))
                                }
                            };
                            // The reference is the set of cell it spills into.
                            let (row1, column1, row2, column2) = parse_range(range)
                                .map_err(|_| XlsxError::Xml(format!("Invalid range: {}", range)))?;
                            // (row1, colum1) has to be this cell. We need to mark all the other ones as part of the array formula
                            if row1 != r_index || column1 != column_index {
                                return Err(XlsxError::Xml(
                                    "The first cell of the range of an array formula must be the anchor cell".to_string(),
                                ));
                            }
                            for r in row1..=row2 {
                                for c in column1..=column2 {
                                    if r == row1 && c == column1 {
                                        // skip the anchor cell
                                        continue;
                                    }
                                    array_cell.insert((r, c), (r_index, column_index));
                                }
                            }
                            if is_dynamic_array {
                                array_kind =
                                    CellArrayKind::DynamicArray(column2 - column1 + 1, row2 - row1 + 1);
                            } else {
                                array_kind =
                                    CellArrayKind::ArrayFormula(column2 - column1 + 1, row2 - row1 + 1);
                            }
                            let formula = formula_node.text().unwrap_or("").to_string();
                            let context = format!("{sheet_name}!{cell_ref}");
                            let formula = from_a1_to_rc(
                                formula,
                                worksheets,
                                context,
                                tables.clone(),
                                defined_names.to_vec(),
                                true,
                            )?;

                            match get_formula_index(&formula, &shared_formulas) {
                                Some(index) => formula_index = index,
                                None => {
                                    shared_formulas.push(formula);
                                    formula_index = shared_formulas.len() as i32 - 1;
                                }
                            }
                        }
                        "normal" => {
                            // Its a cell with a simple formula
                            let formula = formula_node.text().unwrap_or("").to_string();
                            let context = format!("{sheet_name}!{cell_ref}");
                            let formula = from_a1_to_rc(
                                formula,
                                worksheets,
                                context,
                                tables.clone(),
                                defined_names.to_vec(),
                                false,
                            )?;

                            match get_formula_index(&formula, &shared_formulas) {
                                Some(index) => formula_index = index,
                                None => {
                                    shared_formulas.push(formula);
                                    formula_index = shared_formulas.len() as i32 - 1;
                                }
                            }
                        }
                        "hint-volatile" => {}
                        _ => {
                            return Err(XlsxError::Xml(format!(
                                "Invalid formula type {formula_type:?}.",
                            )));
                        }
                    }
                }
                let anchor_cell = array_cell.get(&(r_index, column_index)).cloned();
                let cell = get_cell_from_excel(
                    cell_value,
                    value_metadata,
                    cell_type,
                    cell_style,
                    formula_index,
                    sheet_name,
                    cell_ref,
                    shared_strings,
                    string_index,
                    cell_rich_text,
                    anchor_cell,
                    array_kind,
                );
                data_row.insert(column_index, cell);
            }
            if let Some(row_index) = row_index {
                sheet_data.insert(row_index, data_row);
            } else {
                return Err(XlsxError::Xml(
                    "Row without a row index (r attribute)".to_string(),
                ));
            }
        }
        Ok(())
    }
}

/// What reading one run of rows on its own gives (see [`read_rows_on_threads`]).
struct RowRun {
    /// The rows that carry a height, a style or the hidden flag.
    rows: Vec<Row>,
    /// The cells. A cell holding one of `strings` has `first_new_string` plus the string's
    /// place in `strings` as its shared-string index.
    sheet_data: SheetData,
    /// The inline strings of the run, each once, in the order they first come.
    strings: Vec<String>,
}

/// Reads one run of rows on its own, for [`read_rows_on_threads`]. `None` when the run cannot be
/// read on its own: it is not well-formed, it holds a formula, or a cell names a shared string
/// by an index at or past `first_new_string`.
fn read_row_run(
    template: &RowReader,
    chunk_open: &str,
    chunk: &str,
    first_new_string: usize,
) -> Option<RowRun> {
    let mut reader = RowReader::new(
        template.sheet_name,
        template.worksheets,
        template.tables,
        template.defined_names,
    );
    reader.plain_cells_only = true;
    let mut strings = Vec::new();
    let mut string_index = SharedStringIndex::counting_from(first_new_string);

    let chunk_text = [chunk_open, chunk, ROW_CHUNK_CLOSE].concat();
    let chunk_doc = roxmltree::Document::parse(&chunk_text).ok()?;
    reader
        .read_rows(chunk_doc.root_element(), &mut strings, &mut string_index)
        .ok()?;
    if string_index
        .highest_named
        .is_some_and(|named| named >= first_new_string as i64)
    {
        return None;
    }
    Some(RowRun {
        rows: reader.rows,
        sheet_data: reader.sheet_data,
        strings,
    })
}

/// Reads the runs of rows `chunks` on `threads` threads and adds what they hold to `reader`,
/// `shared_strings` and `string_index`, exactly as reading them one after the other does.
///
/// Parsing the XML of the rows and building the cells is nearly all the time a big sheet takes
/// to load, and for a sheet of plain values one run of rows does not depend on another. Only
/// the shared-string table does: a cell with an inline string holds the place of its text in
/// the table, and the table grows in the order the texts first come. So each run is read on its
/// own with a table of its own, and the runs are then joined in their order: the texts of a run
/// are entered in the workbook's table, and the run's cells are renumbered to it.
///
/// A sheet with formulas is not read this way, and neither is one with a cell that names a
/// shared string past the table of the file (it could mean an inline string of an earlier
/// run). Returns `false` then, or when a run cannot be read at all, with nothing changed: the
/// caller reads the runs one after the other, which also finds the error to report.
fn read_rows_on_threads(
    reader: &mut RowReader,
    chunk_open: &str,
    chunks: &[&str],
    threads: usize,
    shared_strings: &mut Vec<String>,
    string_index: &mut SharedStringIndex,
) -> bool {
    let first_new_string = shared_strings.len();
    if first_new_string > (i32::MAX / 2) as usize {
        return false;
    }

    let next = AtomicUsize::new(0);
    let gave_up = AtomicBool::new(false);
    let template: &RowReader = reader;
    let read_by_thread: Vec<Option<Vec<(usize, RowRun)>>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut read = Vec::new();
                    while !gave_up.load(Ordering::Relaxed) {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(chunk) = chunks.get(at) else {
                            break;
                        };
                        match read_row_run(template, chunk_open, chunk, first_new_string) {
                            Some(run) => read.push((at, run)),
                            None => gave_up.store(true, Ordering::Relaxed),
                        }
                    }
                    read
                })
            })
            .collect();
        // a thread that panicked gives `None`
        workers
            .into_iter()
            .map(|worker| worker.join().ok())
            .collect()
    });
    if gave_up.load(Ordering::Relaxed) {
        return false;
    }
    let mut runs: Vec<(usize, RowRun)> = Vec::with_capacity(chunks.len());
    for read in read_by_thread {
        match read {
            Some(read) => runs.extend(read),
            None => return false,
        }
    }
    if runs.len() != chunks.len() {
        return false;
    }
    runs.sort_unstable_by_key(|(at, _)| *at);

    let first_new_string = first_new_string as i32;
    for (_, run) in runs {
        let place_in_table: Vec<i32> = run
            .strings
            .into_iter()
            .map(|text| string_index.intern_owned(shared_strings, text) as i32)
            .collect();
        reader.rows.extend(run.rows);
        for (row_index, mut cells) in run.sheet_data {
            for cell in cells.values_mut() {
                if let Cell::SharedString { si, .. } = cell {
                    if *si >= first_new_string {
                        *si = place_in_table[(*si - first_new_string) as usize];
                    }
                }
            }
            reader.sheet_data.insert(row_index, cells);
        }
    }
    #[cfg(test)]
    SHEETS_READ_ON_THREADS.with(|count| count.set(count.get() + 1));
    true
}

/// Builds the worksheet from the XML of its part.
///
/// `text` is the whole part and `rows_text` is `None`; or `text` is the part with the content
/// of `<sheetData>` cut out, and `rows_text` is that content, to be read in runs of rows of
/// about `chunk_bytes` (see [`load_sheet`]).
#[allow(clippy::too_many_arguments)]
fn parse_sheet(
    text: &str,
    rows_text: Option<&str>,
    chunk_bytes: usize,
    settings: &SheetSettings,
    worksheets: &[String],
    tables: &HashMap<String, Table>,
    shared_strings: &mut Vec<String>,
    string_index: &mut SharedStringIndex,
    defined_names: &[DefinedNameS],
    theme: &Theme,
    dxfs: &mut Vec<Dxf>,
) -> Result<(Worksheet, bool), XlsxError> {
    let sheet_name = &settings.name;
    let sheet_id = settings.id;
    let state = &settings.state;

    let doc = roxmltree::Document::parse(text)?;
    let ws = doc
        .root()
        .first_child()
        .ok_or_else(|| XlsxError::Xml("Corrupt XML structure".to_string()))?;

    let dimension = load_dimension(ws);

    let sheet_view = get_sheet_view(ws);

    let cols = load_columns(ws)?;
    let color = load_sheet_color(ws, theme)?;

    // sheetData
    // <row r="1" spans="1:15" x14ac:dyDescent="0.35">
    //     <c r="A1" t="s">
    //         <v>0</v>
    //     </c>
    //     <c r="D1">
    //         <f>C1+1</f>
    //     </c>
    // </row>

    let sheet_data_nodes = ws
        .children()
        .filter(|n| n.has_tag_name("sheetData"))
        .collect::<Vec<Node>>()[0];

    // Where the rows come from. With `rows_text` the part's `<sheetData>` content was cut out of
    // `text` before it was parsed: the rows are then read from one small DOM per run of rows, so
    // the memory this takes does not grow with the size of the sheet, and several runs can be
    // read at the same time. Without it, they are the children of `<sheetData>` in the DOM of
    // the whole part.
    let mut reader = RowReader::new(sheet_name, worksheets, tables, defined_names);
    match rows_text {
        None => reader.read_rows(sheet_data_nodes, shared_strings, string_index)?,
        Some(rows_text) => {
            if sheet_data_nodes.first_child().is_some() {
                return Err(XlsxError::Xml(
                    "sheetData was not cut out of the worksheet XML".to_string(),
                ));
            }
            let chunk_open = row_chunk_open_tag(sheet_data_nodes);
            let chunks: Vec<&str> = RowChunks::new(rows_text, chunk_bytes).collect();
            let threads = row_threads(rows_text.len(), chunks.len());
            let read = threads > 1
                && read_rows_on_threads(
                    &mut reader,
                    &chunk_open,
                    &chunks,
                    threads,
                    shared_strings,
                    string_index,
                );
            if !read {
                for &chunk in &chunks {
                    let chunk_text = [chunk_open.as_str(), chunk, ROW_CHUNK_CLOSE].concat();
                    let chunk_doc = roxmltree::Document::parse(&chunk_text)?;
                    reader.read_rows(chunk_doc.root_element(), shared_strings, string_index)?;
                }
            }
        }
    }
    let RowReader {
        rows,
        sheet_data,
        shared_formulas,
        ..
    } = reader;

    let merge_cells = load_merge_cells(ws)?;

    let conditional_formatting = load_conditional_formatting(ws, theme, dxfs)?;
    // pageSetup
    // <pageSetup orientation="portrait" r:id="rId1"/>

    let mut views = HashMap::new();
    views.insert(
        0,
        WorksheetView {
            row: sheet_view.selected_row,
            column: sheet_view.selected_column,
            range: sheet_view.range,
            top_row: 1,
            left_column: 1,
        },
    );

    Ok((
        Worksheet {
            dimension,
            cols,
            rows,
            shared_formulas,
            sheet_data,
            name: sheet_name.to_string(),
            sheet_id,
            state: state.to_owned(),
            color,
            merge_cells,
            comments: settings.comments.clone(),
            frozen_rows: sheet_view.frozen_rows,
            frozen_columns: sheet_view.frozen_columns,
            show_grid_lines: sheet_view.show_grid_lines,
            views,
            conditional_formatting,
        },
        sheet_view.is_selected,
    ))
}

pub(super) fn load_sheets<R: Read + std::io::Seek>(
    archive: &mut zip::read::ZipArchive<R>,
    rels: &HashMap<String, Relationship>,
    workbook: &WorkbookXML,
    tables: &mut HashMap<String, Table>,
    shared_strings: &mut Vec<String>,
    theme: &Theme,
    dxfs: &mut Vec<Dxf>,
) -> Result<(Vec<Worksheet>, u32), XlsxError> {
    // One text -> index map for the whole workbook: every sheet interns into the same table.
    let mut string_index = SharedStringIndex::new();
    // load comments and tables
    let mut comments = HashMap::new();
    for sheet in &workbook.worksheets {
        let rel = &rels[&sheet.id];
        if rel.rel_type.ends_with("worksheet") {
            let path = &rel.target;
            let path = if let Some(p) = path.strip_prefix('/') {
                p.to_string()
            } else {
                format!("xl/{path}")
            };
            comments.insert(
                &sheet.id,
                load_sheet_rels(archive, &path, tables, &sheet.name)?,
            );
        }
    }

    // load all sheets
    let worksheets: &Vec<String> = &workbook.worksheets.iter().map(|s| s.name.clone()).collect();
    let mut sheets = Vec::new();
    let mut selected_sheet = 0;
    let mut sheet_index = 0;

    let defined_names = workbook.get_defined_names_with_scope();

    for sheet in &workbook.worksheets {
        let sheet_name = &sheet.name;
        let rel_id = &sheet.id;
        let state = &sheet.state;
        let rel = &rels[rel_id];
        if rel.rel_type.ends_with("worksheet") {
            let path = &rel.target;
            let path = if let Some(p) = path.strip_prefix('/') {
                p.to_string()
            } else {
                format!("xl/{path}")
            };
            let settings = SheetSettings {
                name: sheet_name.to_string(),
                id: sheet.sheet_id,
                state: state.clone(),
                comments: comments
                    .get(rel_id)
                    .ok_or_else(|| XlsxError::Xml("Corrupt XML structure".to_string()))?
                    .to_vec(),
            };
            let (s, is_selected) = load_sheet(
                archive,
                &path,
                settings,
                worksheets,
                tables,
                shared_strings,
                &mut string_index,
                defined_names.clone(),
                theme,
                dxfs,
            )?;
            if is_selected {
                selected_sheet = sheet_index;
            }
            sheets.push(s);
            sheet_index += 1;
        }
    }
    Ok((sheets, selected_sheet))
}

#[cfg(test)]
mod tests {
    use std::sync::{atomic::Ordering, Mutex};

    use super::{
        split_sheet_data, RowChunks, SHEETS_READ_ON_THREADS, SHEET_CHUNK_BYTES, SHEET_ROW_THREADS,
    };
    use crate::import::load_from_xlsx_bytes;
    use crate::import::worksheets::{get_sheet_view, parse_reference};

    const MAIN_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

    #[test]
    fn frozen_panes_are_read_without_a_selection_element() {
        // What a writer that never records a selection produces for a frozen header row.
        let xml = format!(
            r#"<worksheet xmlns="{MAIN_NS}"><sheetViews><sheetView showGridLines="0" tabSelected="1" workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews><sheetData/></worksheet>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let view = get_sheet_view(doc.root_element());
        assert_eq!(view.frozen_rows, 1);
        assert_eq!(view.frozen_columns, 0);
        assert!(view.is_selected);
        assert!(!view.show_grid_lines);
        // With nothing recorded, the selection is A1.
        assert_eq!((view.selected_row, view.selected_column), (1, 1));
        assert_eq!(view.range, [1, 1, 1, 1]);
    }

    #[test]
    fn selection_is_still_read_next_to_frozen_panes() {
        let xml = format!(
            r#"<worksheet xmlns="{MAIN_NS}"><sheetViews><sheetView workbookViewId="0"><pane xSplit="3" ySplit="2" topLeftCell="D3" activePane="bottomRight" state="frozen"/><selection pane="bottomRight" activeCell="K16" sqref="K16:L17"/></sheetView></sheetViews><sheetData/></worksheet>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let view = get_sheet_view(doc.root_element());
        assert_eq!((view.frozen_rows, view.frozen_columns), (2, 3));
        assert_eq!((view.selected_row, view.selected_column), (16, 11));
        assert_eq!(view.range, [16, 11, 17, 12]);
        assert!(!view.is_selected);
        assert!(view.show_grid_lines);
    }

    /// The tests that set [`SHEET_CHUNK_BYTES`] take this, so that one does not change the size
    /// under the other. (Any size must load the same workbook, so other tests do not care.)
    static CHUNK_SIZE_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn row_chunks_end_after_a_row() {
        let rows = r#"<row r="1"><c r="A1"/></row><row r="2"/><row r="3"><c r="A3"/></row>  "#;
        // As small as they get: a run ends after a `</row>`, so a row without an end tag of its
        // own goes with the next one, and white space after the last row stays with it.
        let chunks: Vec<&str> = RowChunks::new(rows, 1).collect();
        assert_eq!(
            chunks,
            vec![
                r#"<row r="1"><c r="A1"/></row>"#,
                r#"<row r="2"/><row r="3"><c r="A3"/></row>  "#,
            ]
        );
        // Whatever the size, the runs together are the whole text.
        for target in [0, 1, 7, 30, 1000] {
            let joined: String = RowChunks::new(rows, target).collect();
            assert_eq!(joined, rows);
        }
        assert_eq!(RowChunks::new("", 10).count(), 0);
        // The size may land inside a multi-byte character.
        let hebrew = "<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>שלום</t></is></c></row><row r=\"2\"></row>";
        for target in 0..hebrew.len() + 2 {
            let joined: String = RowChunks::new(hebrew, target).collect();
            assert_eq!(joined, hebrew);
        }
    }

    #[test]
    fn split_sheet_data_finds_the_rows() {
        let text = r#"<worksheet xmlns="m"><dimension ref="A1"/><sheetData><row r="1"/></sheetData><mergeCells/></worksheet>"#;
        let split = split_sheet_data(text).unwrap();
        assert_eq!(
            split.before,
            r#"<worksheet xmlns="m"><dimension ref="A1"/><sheetData>"#
        );
        assert_eq!(split.rows, r#"<row r="1"/>"#);
        assert_eq!(split.after, "</sheetData><mergeCells/></worksheet>");

        // Attributes on the start tag, one with a `>` in its value; white space in the end tag.
        let text =
            "<worksheet><sheetData a='x>y' b=\"1\">\n<row r=\"1\"/>\n</sheetData ></worksheet>";
        let split = split_sheet_data(text).unwrap();
        assert_eq!(split.before, "<worksheet><sheetData a='x>y' b=\"1\">");
        assert_eq!(split.rows, "\n<row r=\"1\"/>\n");
        assert_eq!(split.after, "</sheetData ></worksheet>");

        // Shapes it leaves to the whole-part reading.
        assert!(split_sheet_data("<worksheet><sheetData/></worksheet>").is_none());
        assert!(split_sheet_data("<worksheet><sheetData /></worksheet>").is_none());
        assert!(split_sheet_data(
            "<worksheet><x:sheetData><x:row r=\"1\"/></x:sheetData></worksheet>"
        )
        .is_none());
        assert!(split_sheet_data("<worksheet><sheetDataX></sheetDataX></worksheet>").is_none());
        assert!(split_sheet_data("<worksheet/>").is_none());
    }

    /// Every workbook under `tests/` loads to the same thing whether its sheets are read one row
    /// at a time, in runs of rows, or from one DOM of the whole part.
    #[test]
    fn sheets_load_the_same_in_chunks_of_rows() {
        let _guard = CHUNK_SIZE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let default_bytes = SHEET_CHUNK_BYTES.load(Ordering::Relaxed);
        let mut compared = 0;
        for entry in std::fs::read_dir("tests").unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("xlsx") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let load = |chunk_bytes: usize, threads: usize| {
                SHEET_CHUNK_BYTES.store(chunk_bytes, Ordering::Relaxed);
                SHEET_ROW_THREADS.store(threads, Ordering::Relaxed);
                load_from_xlsx_bytes(&bytes, "workbook", "en", "UTC").map_err(|e| e.to_string())
            };
            let whole = load(0, 1);
            for chunk_bytes in [1, 300, default_bytes] {
                // On one thread, and with the runs of rows shared out among three. Most of these
                // workbooks have formulas, which sends the second back to the first.
                for threads in [1, 3] {
                    assert_eq!(
                        load(chunk_bytes, threads),
                        whole,
                        "{} in chunks of {chunk_bytes} bytes on {threads} threads",
                        path.display()
                    );
                }
            }
            compared += 1;
        }
        SHEET_CHUNK_BYTES.store(default_bytes, Ordering::Relaxed);
        SHEET_ROW_THREADS.store(0, Ordering::Relaxed);
        assert!(compared > 5, "the test workbooks were not found");
    }

    /// `original` with the XML of its first sheet part put through `change`.
    fn with_sheet1(original: &[u8], change: impl Fn(String) -> String) -> Vec<u8> {
        with_parts(original, |name| name == "xl/worksheets/sheet1.xml", change)
    }

    /// `original` with the XML of every part whose name `chosen` picks put through `change`.
    fn with_parts(
        original: &[u8],
        chosen: impl Fn(&str) -> bool,
        change: impl Fn(String) -> String,
    ) -> Vec<u8> {
        use std::io::{Cursor, Read, Write};

        let mut archive = zip::ZipArchive::new(Cursor::new(original)).unwrap();
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut changed = false;
        for i in 0..archive.len() {
            let mut file = archive.by_index(i).unwrap();
            let name = file.name().to_string();
            if file.is_dir() {
                writer
                    .add_directory(name, zip::write::FileOptions::default())
                    .unwrap();
                continue;
            }
            let mut content = Vec::new();
            file.read_to_end(&mut content).unwrap();
            if chosen(&name) {
                content = change(String::from_utf8(content).unwrap()).into_bytes();
                changed = true;
            }
            writer
                .start_file(name, zip::write::FileOptions::default())
                .unwrap();
            writer.write_all(&content).unwrap();
        }
        assert!(changed);
        writer.finish().unwrap().into_inner()
    }

    /// A sheet of `rows` rows of plain values of every kind: inline strings that are new in each
    /// row and ones that come again and again, numbers, string results without a formula (which
    /// are entered in the shared strings too), booleans, and rows with a height. With
    /// `table_string`, some cells name the first string of the file's own table; with
    /// `odd_string`, one cell in the middle names the shared string of that index.
    fn plain_sheet_xml(rows: usize, table_string: bool, odd_string: Option<usize>) -> String {
        let mut xml = format!(r#"<worksheet xmlns="{MAIN_NS}"><sheetData>"#);
        for r in 1..=rows {
            let height = if r % 7 == 0 {
                r#" ht="30" customHeight="1""#
            } else {
                ""
            };
            let group = r % 5;
            let code = r % 11;
            xml.push_str(&format!(
                r#"<row r="{r}"{height}><c r="A{r}" t="inlineStr"><is><t>item {r}</t></is></c><c r="B{r}" t="inlineStr"><is><t>group {group}</t></is></c><c r="C{r}"><v>{r}.5</v></c><c r="D{r}" t="str"><v>קוד {code}</v></c><c r="E{r}" t="b"><v>1</v></c>"#
            ));
            if table_string && r % 3 == 0 {
                xml.push_str(&format!(r#"<c r="F{r}" t="s"><v>0</v></c>"#));
            }
            if let Some(index) = odd_string {
                if r == rows / 2 {
                    xml.push_str(&format!(r#"<c r="G{r}" t="s"><v>{index}</v></c>"#));
                }
            }
            xml.push_str("</row>");
        }
        xml.push_str("</sheetData></worksheet>");
        xml
    }

    /// A sheet of plain values is read on several threads, and loads to exactly what one thread
    /// makes of it: the same cells, and the same shared strings in the same order.
    #[test]
    fn plain_rows_load_the_same_on_several_threads() {
        let original = std::fs::read("tests/dynamic_arrays.xlsx").unwrap();

        let _guard = CHUNK_SIZE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let default_bytes = SHEET_CHUNK_BYTES.load(Ordering::Relaxed);
        // The workbook, and how many sheets were read on more than one thread to load it.
        let load = |bytes: &[u8], chunk_bytes: usize, threads: usize| {
            SHEET_CHUNK_BYTES.store(chunk_bytes, Ordering::Relaxed);
            SHEET_ROW_THREADS.store(threads, Ordering::Relaxed);
            let before = SHEETS_READ_ON_THREADS.with(|count| count.get());
            let workbook = load_from_xlsx_bytes(bytes, "workbook", "en", "UTC").unwrap();
            (
                workbook,
                SHEETS_READ_ON_THREADS.with(|count| count.get()) - before,
            )
        };
        let table_len = load(&original, 0, 1).0.shared_strings.len();

        let plain = with_sheet1(&original, |_| plain_sheet_xml(400, table_len > 0, None));
        let (whole, _) = load(&plain, 0, 1);
        let sheet = &whole.worksheets[0];
        assert_eq!(sheet.sheet_data.len(), 400);
        assert_eq!(sheet.rows.len(), 400 / 7);
        // 400 items, 5 groups and 11 codes, after the strings of the file's own table
        assert_eq!(whole.shared_strings.len(), table_len + 400 + 5 + 11);
        assert_eq!(whole.shared_strings[table_len], "item 1");
        assert_eq!(whole.shared_strings[table_len + 1], "group 1");
        assert_eq!(whole.shared_strings[table_len + 2], "קוד 1");
        assert_eq!(whole.shared_strings[table_len + 3], "item 2");

        let (one_thread, on_threads) = load(&plain, 300, 1);
        assert_eq!(on_threads, 0);
        assert_eq!(one_thread, whole);
        for threads in [2, 4] {
            for chunk_bytes in [1, 300, 5000] {
                let (several, on_threads) = load(&plain, chunk_bytes, threads);
                assert_eq!(
                    on_threads, 1,
                    "runs of {chunk_bytes} bytes were not read on {threads} threads"
                );
                assert_eq!(
                    several, whole,
                    "runs of {chunk_bytes} bytes on {threads} threads"
                );
            }
        }

        // One cell names a shared string past the table of the file. Read in order, that is the
        // third inline string of the sheet; a run read on its own cannot know. So the sheet is
        // read on one thread.
        let odd = with_sheet1(&original, |_| {
            plain_sheet_xml(400, table_len > 0, Some(table_len + 2))
        });
        let (whole, _) = load(&odd, 0, 1);
        let (several, on_threads) = load(&odd, 300, 4);
        assert_eq!(on_threads, 0);
        assert_eq!(several, whole);

        SHEET_CHUNK_BYTES.store(default_bytes, Ordering::Relaxed);
        SHEET_ROW_THREADS.store(0, Ordering::Relaxed);
    }

    /// A workbook written with a line break and indentation in front of every element (as XML
    /// libraries do when asked for readable output) loads to what the same workbook written
    /// without them loads to. The white space is a text node among the children of `cols`,
    /// `sheetData`, `row`, `fonts`, `cellXfs` and so on, and has no attributes to read.
    #[test]
    fn white_space_between_elements_changes_nothing() {
        // White space in front of every start tag. None goes in front of an end tag, so the
        // text of an empty `<t></t>` or `<v></v>` stays empty.
        fn indented(xml: &str) -> String {
            let mut out = String::with_capacity(xml.len() + xml.len() / 4);
            let mut chars = xml.chars().peekable();
            let mut previous = ' ';
            while let Some(c) = chars.next() {
                if c == '<' && previous == '>' && chars.peek().is_some_and(|next| *next != '/') {
                    out.push_str("\r\n    ");
                }
                out.push(c);
                previous = c;
            }
            out
        }
        let in_sheets_and_styles =
            |name: &str| name.starts_with("xl/worksheets/sheet") || name == "xl/styles.xml";

        let mut compared = 0;
        for entry in std::fs::read_dir("tests").unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("xlsx") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let Ok(plain) = load_from_xlsx_bytes(&bytes, "workbook", "en", "UTC") else {
                continue;
            };
            // The runs of an inline rich text are the one place in a sheet where white space
            // between elements could be taken for content: a workbook with one is left out.
            let rich_inline_text = std::cell::Cell::new(false);
            let spaced = with_parts(&bytes, in_sheets_and_styles, |xml| {
                if xml.contains("<is><r>") {
                    rich_inline_text.set(true);
                }
                indented(&xml)
            });
            if rich_inline_text.get() {
                continue;
            }
            let loaded = load_from_xlsx_bytes(&spaced, "workbook", "en", "UTC")
                .map_err(|e| format!("{}: {e}", path.display()));
            assert_eq!(loaded, Ok(plain), "{}", path.display());
            compared += 1;
        }
        assert!(compared > 5, "the test workbooks were not found");
    }

    /// A cut in the wrong place (here: at a `</row>` inside a comment) leaves a run of rows that
    /// is not well-formed. The sheet is then read from one DOM, and nothing of the first attempt
    /// is left behind: this sheet has formula string results, which add shared strings as the
    /// rows load.
    #[test]
    fn a_sheet_that_cannot_be_read_in_chunks_is_read_whole() {
        use std::io::{Cursor, Read, Write};

        let original = std::fs::read("tests/dynamic_arrays.xlsx").unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(&original[..])).unwrap();
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut changed = false;
        for i in 0..archive.len() {
            let mut file = archive.by_index(i).unwrap();
            let name = file.name().to_string();
            if file.is_dir() {
                writer
                    .add_directory(name, zip::write::FileOptions::default())
                    .unwrap();
                continue;
            }
            let mut content = Vec::new();
            file.read_to_end(&mut content).unwrap();
            if name == "xl/worksheets/sheet1.xml" {
                let xml = String::from_utf8(content).unwrap();
                let at = xml.rfind("<v>").unwrap();
                content = format!("{}<!-- </row> -->{}", &xml[..at], &xml[at..]).into_bytes();
                changed = true;
            }
            writer
                .start_file(name, zip::write::FileOptions::default())
                .unwrap();
            writer.write_all(&content).unwrap();
        }
        assert!(changed);
        let bytes = writer.finish().unwrap().into_inner();

        let _guard = CHUNK_SIZE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let default_bytes = SHEET_CHUNK_BYTES.load(Ordering::Relaxed);
        SHEET_CHUNK_BYTES.store(0, Ordering::Relaxed);
        let whole = load_from_xlsx_bytes(&bytes, "workbook", "en", "UTC").unwrap();
        SHEET_CHUNK_BYTES.store(1, Ordering::Relaxed);
        let chunked = load_from_xlsx_bytes(&bytes, "workbook", "en", "UTC").unwrap();
        SHEET_CHUNK_BYTES.store(default_bytes, Ordering::Relaxed);
        assert_eq!(chunked, whole);
    }

    #[test]
    fn parse_reference_works() {
        let cell_reference = parse_reference("📈 Overview!B2");
        assert!(cell_reference.is_ok());
        let cell_reference = cell_reference.unwrap();
        assert_eq!(cell_reference.sheet, "📈 Overview");
    }
}
