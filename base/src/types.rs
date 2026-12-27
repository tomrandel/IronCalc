use bitcode::{Decode, Encode};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fmt::Display};

use crate::{cf_types::ConditionalFormatting, expressions::token::Error};

fn default_as_false() -> bool {
    false
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone, Default)]
#[serde(untagged)]
pub enum Color {
    Rgb(String),
    /// Theme slot index and tint. Tint ∈ [-1, 1]: positive lightens, negative darkens.
    Theme(i32, f64),
    /// No color — equivalent to OOXML `<color auto="1"/>` or absence of `<color>`.
    #[default]
    None,
}

/// Valid hex colors are #FFAABB
/// #fff is not valid
fn is_valid_hex_color(color: &str) -> bool {
    if color.chars().count() != 7 {
        return false;
    }
    if !color.starts_with('#') {
        return false;
    }
    if let Ok(z) = i32::from_str_radix(&color[1..], 16) {
        if (0..=0xffffff).contains(&z) {
            return true;
        }
    }
    false
}

impl Color {
    pub fn is_none(&self) -> bool {
        matches!(self, Color::None)
    }

    pub fn is_some(&self) -> bool {
        !matches!(self, Color::None)
    }

    /// Resolves the color to a `#RRGGBB` string, consulting the workbook theme when needed.
    /// Returns an empty string for `Color::None`.
    pub fn to_rgb(&self, theme: &Theme) -> String {
        match self {
            Color::Rgb(s) => s.clone(),
            Color::Theme(idx, tint) => theme.resolve(*idx, *tint),
            Color::None => String::new(),
        }
    }

    pub fn from_rgb(color: &str) -> Result<Self, String> {
        if is_valid_hex_color(color) {
            return Ok(Color::Rgb(color.to_string()));
        }
        Err(format!("Invalid color: '{}'.", color))
    }

    /// Parses a color from the JS/WASM parameter format:
    /// - `""` => `Color::None`
    /// - `"#RRGGBB"` => `Color::Rgb(...)`
    /// - `"[index, tint]"` => `Color::Theme(index, tint)`
    pub fn from_param(s: &str) -> Result<Self, String> {
        if s.is_empty() {
            return Ok(Color::None);
        }
        if is_valid_hex_color(s) {
            return Ok(Color::Rgb(s.to_string()));
        }
        if let Some(inner) = s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let mut parts = inner.splitn(2, ',');
            if let (Some(idx_str), Some(tint_str)) = (parts.next(), parts.next()) {
                if let (Ok(idx), Ok(tint)) = (
                    idx_str.trim().parse::<i32>(),
                    tint_str.trim().parse::<f64>(),
                ) {
                    return Ok(Color::Theme(idx, tint));
                }
            }
        }
        Err(format!("Invalid color: '{}'.", s))
    }
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct Metadata {
    pub application: String,
    pub app_version: String,
    pub creator: String,
    pub last_modified_by: String,
    pub created: String,       // "2020-08-06T21:20:53Z",
    pub last_modified: String, //"2020-11-20T16:24:35"
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct WorkbookSettings {
    pub tz: String,
    pub locale: String,
}

/// A Workbook View tracks of the selected sheet for each view
#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct WorkbookView {
    /// The index of the currently selected sheet.
    pub sheet: u32,
    /// The current width of the window
    pub window_width: i64,
    /// The current height of the window
    pub window_height: i64,
}

/// An internal representation of an IronCalc Workbook
#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct Workbook {
    pub shared_strings: Vec<String>,
    pub defined_names: Vec<DefinedName>,
    pub worksheets: Vec<Worksheet>,
    pub styles: Styles,
    pub name: String,
    pub settings: WorkbookSettings,
    pub metadata: Metadata,
    pub tables: HashMap<String, Table>,
    pub views: HashMap<u32, WorkbookView>,
    pub theme: Theme,
}

/// A defined name. The `sheet_id` is the sheet index in case the name is local
#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct DefinedName {
    pub name: String,
    pub formula: String,
    pub sheet_id: Option<u32>,
}

/// * state:
///   18.18.68 ST_SheetState (Sheet Visibility Types)
///   hidden, veryHidden, visible
#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub enum SheetState {
    Visible,
    Hidden,
    VeryHidden,
}

impl Display for SheetState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            SheetState::Visible => write!(formatter, "visible"),
            SheetState::Hidden => write!(formatter, "hidden"),
            SheetState::VeryHidden => write!(formatter, "veryHidden"),
        }
    }
}

/// Represents the state of the worksheet as seen by the user. This includes
/// details such as the currently selected cell, the visible range, and the
/// position of the viewport.
#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct WorksheetView {
    /// The row index of the currently selected cell.
    pub row: i32,
    /// The column index of the currently selected cell.
    pub column: i32,
    /// The selected range in the worksheet, specified as [start_row, start_column, end_row, end_column].
    pub range: [i32; 4],
    /// The row index of the topmost visible cell in the worksheet view.
    pub top_row: i32,
    /// The column index of the leftmost visible cell in the worksheet view.
    pub left_column: i32,
}

/// Internal representation of a worksheet Excel object
#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct Worksheet {
    pub dimension: String,
    pub cols: Vec<Col>,
    pub rows: Vec<Row>,
    pub name: String,
    pub sheet_data: SheetData,
    pub shared_formulas: Vec<String>,
    pub sheet_id: u32,
    pub state: SheetState,
    pub color: Color,
    pub merge_cells: Vec<String>,
    pub comments: Vec<Comment>,
    pub frozen_rows: i32,
    pub frozen_columns: i32,
    pub views: HashMap<u32, WorksheetView>,
    /// Whether or not to show the grid lines in the worksheet
    pub show_grid_lines: bool,
    pub conditional_formatting: Vec<ConditionalFormatting>,
}

/// Internal representation of Excel's sheet_data
/// It is row first and because of this all of our API's should be row first
pub type SheetData = HashMap<i32, RowCells>;

/// The cells of one row, by column number.
///
/// A list kept sorted by column, with the methods of the `HashMap<i32, Cell>` it stands in for.
/// A hash map per row costs a table of spare buckets for every row of the sheet: for a sheet of
/// 69,000 rows of seven cells that was about 75 MB, against 45 MB for the cells themselves. A row
/// is short and is mostly filled from left to right, so a sorted list finds a cell as fast, takes
/// only the room of its cells, and hands them out in column order.
#[derive(Encode, Decode, Debug, PartialEq, Clone, Default)]
pub struct RowCells {
    /// Sorted by column, each column at most once.
    cells: Vec<(i32, Cell)>,
}

impl RowCells {
    /// A row without cells.
    pub fn new() -> Self {
        RowCells { cells: Vec::new() }
    }

    /// A row without cells, with room for `capacity` of them.
    pub fn with_capacity(capacity: usize) -> Self {
        RowCells {
            cells: Vec::with_capacity(capacity),
        }
    }

    /// Where the cell of `column` is (`Ok`), or where it would have to go (`Err`).
    fn position(&self, column: i32) -> Result<usize, usize> {
        match self.cells.last() {
            None => Err(0),
            // the usual case when a row is filled from left to right
            Some((last, _)) if *last < column => Err(self.cells.len()),
            Some(_) => self.cells.binary_search_by_key(&column, |(c, _)| *c),
        }
    }

    pub fn get(&self, column: &i32) -> Option<&Cell> {
        let at = self.position(*column).ok()?;
        Some(&self.cells[at].1)
    }

    pub fn get_mut(&mut self, column: &i32) -> Option<&mut Cell> {
        let at = self.position(*column).ok()?;
        Some(&mut self.cells[at].1)
    }

    pub fn contains_key(&self, column: &i32) -> bool {
        self.position(*column).is_ok()
    }

    /// Puts `cell` in `column` and returns the cell that was there.
    pub fn insert(&mut self, column: i32, cell: Cell) -> Option<Cell> {
        match self.position(column) {
            Ok(at) => Some(std::mem::replace(&mut self.cells[at].1, cell)),
            Err(at) => {
                self.cells.insert(at, (column, cell));
                None
            }
        }
    }

    /// Takes the cell of `column` out of the row.
    pub fn remove(&mut self, column: &i32) -> Option<Cell> {
        let at = self.position(*column).ok()?;
        Some(self.cells.remove(at).1)
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    pub fn clear(&mut self) {
        self.cells.clear();
    }

    /// Gives back the room the row holds beyond its cells.
    pub fn shrink_to_fit(&mut self) {
        self.cells.shrink_to_fit();
    }

    /// Keeps the cells for which `keep` says so.
    pub fn retain(&mut self, mut keep: impl FnMut(&i32, &mut Cell) -> bool) {
        self.cells.retain_mut(|(column, cell)| keep(column, cell));
    }

    /// The cells with their columns, in column order.
    pub fn iter(&self) -> RowCellsIter<'_> {
        RowCellsIter {
            cells: self.cells.iter(),
        }
    }

    /// The cells with their columns, in column order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&i32, &mut Cell)> {
        self.cells.iter_mut().map(|(column, cell)| (&*column, cell))
    }

    /// The columns that have a cell, in order.
    pub fn keys(&self) -> impl Iterator<Item = &i32> {
        self.cells.iter().map(|(column, _)| column)
    }

    /// The cells, in column order.
    pub fn values(&self) -> impl Iterator<Item = &Cell> {
        self.cells.iter().map(|(_, cell)| cell)
    }

    /// The cells, in column order.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Cell> {
        self.cells.iter_mut().map(|(_, cell)| cell)
    }
}

/// The cells of a [`RowCells`] with their columns, in column order.
#[derive(Debug, Clone)]
pub struct RowCellsIter<'a> {
    cells: std::slice::Iter<'a, (i32, Cell)>,
}

impl<'a> Iterator for RowCellsIter<'a> {
    type Item = (&'a i32, &'a Cell);

    fn next(&mut self) -> Option<Self::Item> {
        self.cells.next().map(|(column, cell)| (column, cell))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.cells.size_hint()
    }
}

impl DoubleEndedIterator for RowCellsIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.cells.next_back().map(|(column, cell)| (column, cell))
    }
}

impl ExactSizeIterator for RowCellsIter<'_> {}

impl<'a> IntoIterator for &'a RowCells {
    type Item = (&'a i32, &'a Cell);
    type IntoIter = RowCellsIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for RowCells {
    type Item = (i32, Cell);
    type IntoIter = std::vec::IntoIter<(i32, Cell)>;

    fn into_iter(self) -> Self::IntoIter {
        self.cells.into_iter()
    }
}

impl std::ops::Index<&i32> for RowCells {
    type Output = Cell;

    /// The cell of `column`. Panics when the row has none, as a map does.
    #[allow(clippy::expect_used)]
    fn index(&self, column: &i32) -> &Cell {
        self.get(column).expect("no cell in this column of the row")
    }
}

impl FromIterator<(i32, Cell)> for RowCells {
    /// As a map built by inserting one by one: when a column comes more than once, its last
    /// cell stays.
    fn from_iter<I: IntoIterator<Item = (i32, Cell)>>(iter: I) -> Self {
        let mut cells: Vec<(i32, Cell)> = iter.into_iter().collect();
        if !cells.windows(2).all(|pair| pair[0].0 < pair[1].0) {
            // The sort keeps cells of one column in the order given; `dedup_by_key` keeps the
            // first of a run, so the list is turned around for it to keep the last.
            cells.sort_by_key(|(column, _)| *column);
            cells.reverse();
            cells.dedup_by_key(|(column, _)| *column);
            cells.reverse();
        }
        RowCells { cells }
    }
}

impl Extend<(i32, Cell)> for RowCells {
    fn extend<I: IntoIterator<Item = (i32, Cell)>>(&mut self, iter: I) {
        for (column, cell) in iter {
            self.insert(column, cell);
        }
    }
}

// ECMA-376-1:2016 section 18.3.1.73
#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct Row {
    /// Row index
    pub r: i32,
    pub height: f64,
    pub custom_format: bool,
    pub custom_height: bool,
    pub s: i32,
    pub hidden: bool,
}

// ECMA-376-1:2016 section 18.3.1.13
#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct Col {
    // Column definitions are defined on ranges, unlike rows which store unique, per-row entries.
    /// First column affected by this record. Settings apply to column in \[min, max\] range.
    pub min: i32,
    /// Last column affected by this record. Settings apply to column in \[min, max\] range.
    pub max: i32,
    pub width: f64,
    pub custom_width: bool,
    pub hidden: bool,
    pub style: Option<i32>,
}

/// Cell type enum matching Excel TYPE() function values.
#[derive(Debug, Eq, PartialEq)]
pub enum CellType {
    Number = 1,
    Text = 2,
    LogicalValue = 4,
    ErrorValue = 16,
    Array = 64,
    CompoundData = 128,
}

/// The evaluated value stored in a formula cell.
/// `Unevaluated` is a transient state that only exists during evaluation.
#[derive(Encode, Decode, Debug, Clone, PartialEq)]
pub enum FormulaValue {
    Unevaluated,
    Boolean(bool),
    Number(f64),
    Text(String),
    Error {
        ei: Error,
        // Origin cell reference, e.g. "Sheet3!C4"
        o: String,
        // Human-readable error message, e.g. "Not implemented function"
        m: String,
    },
}

/// The value stored in a spill cell (no formula, no origin tracking).
#[derive(Encode, Decode, Debug, Clone, PartialEq)]
pub enum SpillValue {
    Boolean(bool),
    Number(f64),
    Text(String),
    Error(Error),
}

/// Whether an array formula is a CSE (Ctrl+Shift+Enter) formula or a dynamic formula.
#[derive(Encode, Decode, Debug, Clone, PartialEq)]
pub enum ArrayKind {
    /// Ctrl+Shift+Enter array formula: fills a fixed declared range.
    Cse,
    /// Dynamic array formula: spills into adjacent cells automatically.
    Dynamic,
}

// A cell in a worksheet.
// Every cell has a style index (s) pointing to cell_xfs in the workbook styles.
// Other fields:
// * `f`    — formula index into the sheet's shared_formulas list
// * `si`   — shared string index (SharedString cells only)
// * `v`    — evaluated value (formula/spill cells)
// * `r`    — spill range (width, height) for array/dynamic formula anchors
// * `kind` — Cse or Dynamic for array formula anchors
// * `a`    — anchor cell (row, column) for spill cells
#[derive(Encode, Decode, Debug, Clone, PartialEq)]
pub enum Cell {
    EmptyCell {
        s: i32,
    },
    BooleanCell {
        v: bool,
        s: i32,
    },
    NumberCell {
        v: f64,
        s: i32,
    },
    // Maybe we should not have this type. In Excel this is just a string
    ErrorCell {
        ei: Error,
        s: i32,
    },
    // Always a shared string
    SharedString {
        si: i32,
        s: i32,
    },
    // A regular (non-array) formula cell.
    // `v` is `Unevaluated` transiently during evaluation, then holds the result.
    CellFormula {
        f: i32,
        s: i32,
        v: FormulaValue,
    },
    // The anchor of an array or dynamic formula.
    // `kind` distinguishes CSE from dynamic; `r` is the spill range (width, height).
    // `v` is `Unevaluated` transiently during evaluation, then holds the anchor cell result.
    ArrayFormula {
        f: i32,
        s: i32,
        r: (i32, i32),
        kind: ArrayKind,
        v: FormulaValue,
    },
    // A spill cell: holds a value produced by an array/dynamic formula at `a` (row, column).
    SpillCell {
        s: i32,
        a: (i32, i32),
        v: SpillValue,
    },
}

impl Default for Cell {
    fn default() -> Self {
        Cell::EmptyCell { s: 0 }
    }
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct Comment {
    pub text: String,
    pub author_name: String,
    pub author_id: Option<String>,
    pub cell_ref: String,
}

// ECMA-376-1:2016 section 18.5.1.2
#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct Table {
    pub name: String,
    pub display_name: String,
    pub sheet_name: String,
    pub reference: String,
    pub totals_row_count: u32,
    pub header_row_count: u32,
    pub header_row_dxf_id: Option<u32>,
    pub data_dxf_id: Option<u32>,
    pub totals_row_dxf_id: Option<u32>,
    pub columns: Vec<TableColumn>,
    pub style_info: TableStyleInfo,
    pub has_filters: bool,
}

// totals_row_label vs totals_row_function might be mutually exclusive. Use an enum?
// the totals_row_function is an enum not String methinks
#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct TableColumn {
    pub id: u32,
    pub name: String,
    pub totals_row_label: Option<String>,
    pub header_row_dxf_id: Option<u32>,
    pub data_dxf_id: Option<u32>,
    pub totals_row_dxf_id: Option<u32>,
    pub totals_row_function: Option<String>,
}

impl Default for TableColumn {
    fn default() -> Self {
        TableColumn {
            id: 0,
            name: "Column".to_string(),
            totals_row_label: None,
            totals_row_function: None,
            data_dxf_id: None,
            header_row_dxf_id: None,
            totals_row_dxf_id: None,
        }
    }
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone, Default)]
pub struct TableStyleInfo {
    pub name: Option<String>,
    pub show_first_column: bool,
    pub show_last_column: bool,
    pub show_row_stripes: bool,
    pub show_column_stripes: bool,
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone, Default)]
pub struct DxfFont {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strike: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub i: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sz: Option<i32>,
    #[serde(skip_serializing_if = "Color::is_none")]
    #[serde(default)]
    pub color: Color,
}

// Dxf stands for "Differential Formatting". It is used in places like:
// * conditional formatting
// * tables
// to specify partial formatting that overrides the cell formatting.
#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone, Default)]
pub struct Dxf {
    pub font: Option<DxfFont>,
    pub fill: Option<Fill>,
    pub border: Option<Border>,
    pub num_fmt: Option<NumFmt>,
    pub alignment: Option<Alignment>,
}

#[derive(Encode, Decode, Debug, PartialEq, Clone)]
pub struct Styles {
    pub num_fmts: Vec<NumFmt>,
    pub fonts: Vec<Font>,
    pub fills: Vec<Fill>,
    pub borders: Vec<Border>,
    pub cell_style_xfs: Vec<CellStyleXfs>,
    pub cell_xfs: Vec<CellXfs>,
    pub cell_styles: Vec<CellStyles>,
    pub dxfs: Vec<Dxf>,
}

impl Default for Styles {
    fn default() -> Self {
        Styles {
            num_fmts: vec![],
            fonts: vec![Default::default()],
            fills: vec![Default::default(), Default::default()],
            borders: vec![Default::default()],
            cell_style_xfs: vec![Default::default()],
            cell_xfs: vec![Default::default()],
            cell_styles: vec![Default::default()],
            dxfs: vec![],
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone)]
pub struct Style {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alignment: Option<Alignment>,
    pub num_fmt: String,
    pub fill: Fill,
    pub font: Font,
    pub border: Border,
    pub quote_prefix: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            alignment: None,
            num_fmt: "general".to_string(),
            fill: Fill::default(),
            font: Font::default(),
            border: Border::default(),
            quote_prefix: false,
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct NumFmt {
    pub num_fmt_id: i32,
    pub format_code: String,
}

impl Default for NumFmt {
    fn default() -> Self {
        NumFmt {
            num_fmt_id: 0,
            format_code: "general".to_string(),
        }
    }
}

// ST_FontScheme simple type (§18.18.33).
// Usually major fonts are used for styles like headings,
// and minor fonts are used for body and paragraph text.
#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum FontScheme {
    #[default]
    Minor,
    Major,
    None,
}

impl Display for FontScheme {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            FontScheme::Minor => write!(formatter, "minor"),
            FontScheme::Major => write!(formatter, "major"),
            FontScheme::None => write!(formatter, "none"),
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone)]
pub struct Font {
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub strike: bool,
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub u: bool, // seems that Excel supports a bit more - double underline / account underline etc.
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub b: bool,
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub i: bool,
    pub sz: i32,
    #[serde(skip_serializing_if = "Color::is_none")]
    #[serde(default)]
    pub color: Color,
    pub name: String,
    // This is the font family fallback
    // 1 -> serif
    // 2 -> sans serif
    // 3 -> monospaced
    // ...
    pub family: i32,
    pub scheme: FontScheme,
}

impl Default for Font {
    fn default() -> Self {
        Font {
            strike: false,
            u: false,
            b: false,
            i: false,
            sz: 12,
            color: Color::None,
            name: "Inter".to_string(),
            family: 2,
            scheme: FontScheme::Minor,
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone, Default)]
pub struct Fill {
    #[serde(skip_serializing_if = "Color::is_none")]
    #[serde(default)]
    pub color: Color,
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum HorizontalAlignment {
    Center,
    CenterContinuous,
    Distributed,
    Fill,
    #[default]
    General,
    Justify,
    Left,
    Right,
}

// Note that alignment in "General" depends on type

impl HorizontalAlignment {
    fn is_default(&self) -> bool {
        self == &HorizontalAlignment::default()
    }
}

// FIXME: Is there a way to generate this automatically?
impl Display for HorizontalAlignment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            HorizontalAlignment::Center => write!(formatter, "center"),
            HorizontalAlignment::CenterContinuous => write!(formatter, "centerContinuous"),
            HorizontalAlignment::Distributed => write!(formatter, "distributed"),
            HorizontalAlignment::Fill => write!(formatter, "fill"),
            HorizontalAlignment::General => write!(formatter, "general"),
            HorizontalAlignment::Justify => write!(formatter, "justify"),
            HorizontalAlignment::Left => write!(formatter, "left"),
            HorizontalAlignment::Right => write!(formatter, "right"),
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum VerticalAlignment {
    #[default]
    Bottom,
    Center,
    Distributed,
    Justify,
    Top,
}

impl VerticalAlignment {
    fn is_default(&self) -> bool {
        self == &VerticalAlignment::default()
    }
}

impl Display for VerticalAlignment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            VerticalAlignment::Bottom => write!(formatter, "bottom"),
            VerticalAlignment::Center => write!(formatter, "center"),
            VerticalAlignment::Distributed => write!(formatter, "distributed"),
            VerticalAlignment::Justify => write!(formatter, "justify"),
            VerticalAlignment::Top => write!(formatter, "top"),
        }
    }
}

// 1762
#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone, Default)]
pub struct Alignment {
    #[serde(default)]
    #[serde(skip_serializing_if = "HorizontalAlignment::is_default")]
    pub horizontal: HorizontalAlignment,
    #[serde(skip_serializing_if = "VerticalAlignment::is_default")]
    #[serde(default)]
    pub vertical: VerticalAlignment,
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub wrap_text: bool,
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct CellStyleXfs {
    pub num_fmt_id: i32,
    pub font_id: i32,
    pub fill_id: i32,
    pub border_id: i32,
    pub apply_number_format: bool,
    pub apply_border: bool,
    pub apply_alignment: bool,
    pub apply_protection: bool,
    pub apply_font: bool,
    pub apply_fill: bool,
}

impl Default for CellStyleXfs {
    fn default() -> Self {
        CellStyleXfs {
            num_fmt_id: 0,
            font_id: 0,
            fill_id: 0,
            border_id: 0,
            apply_number_format: true,
            apply_border: true,
            apply_alignment: true,
            apply_protection: true,
            apply_font: true,
            apply_fill: true,
        }
    }
}

/// The formatting categories a named style includes — Excel's "Style Includes"
/// checkboxes, stored as the `apply*` attributes of the style's `cellStyleXfs`
/// record. Applying the style to a cell only stamps the included categories.
/// The default (like "Normal") includes everything; the built-in "Percent",
/// for example, includes only the number format.
#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone, Copy)]
#[serde(default)]
pub struct StyleIncludes {
    pub number_format: bool,
    pub font: bool,
    pub fill: bool,
    pub border: bool,
    pub alignment: bool,
    pub protection: bool,
}

impl Default for StyleIncludes {
    fn default() -> Self {
        StyleIncludes {
            number_format: true,
            font: true,
            fill: true,
            border: true,
            alignment: true,
            protection: true,
        }
    }
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone, Default)]
pub struct CellXfs {
    pub xf_id: i32,
    pub num_fmt_id: i32,
    pub font_id: i32,
    pub fill_id: i32,
    pub border_id: i32,
    pub apply_number_format: bool,
    pub apply_border: bool,
    pub apply_alignment: bool,
    pub apply_protection: bool,
    pub apply_font: bool,
    pub apply_fill: bool,
    pub quote_prefix: bool,
    pub alignment: Option<Alignment>,
}

#[derive(Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct CellStyles {
    pub name: String,
    pub xf_id: i32,
    pub builtin_id: i32,
}

impl Default for CellStyles {
    fn default() -> Self {
        CellStyles {
            name: "normal".to_string(),
            xf_id: 0,
            builtin_id: 0,
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, PartialOrd, Clone)]
#[serde(rename_all = "lowercase")]
pub enum BorderStyle {
    Thin,
    Medium,
    Thick,
    Double,
    Dotted,
    SlantDashDot,
    MediumDashed,
    MediumDashDotDot,
    MediumDashDot,
}

impl Display for BorderStyle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            BorderStyle::Thin => write!(formatter, "thin"),
            BorderStyle::Thick => write!(formatter, "thick"),
            BorderStyle::SlantDashDot => write!(formatter, "slantdashdot"),
            BorderStyle::MediumDashed => write!(formatter, "mediumdashed"),
            BorderStyle::MediumDashDotDot => write!(formatter, "mediumdashdotdot"),
            BorderStyle::MediumDashDot => write!(formatter, "mediumdashdot"),
            BorderStyle::Medium => write!(formatter, "medium"),
            BorderStyle::Double => write!(formatter, "double"),
            BorderStyle::Dotted => write!(formatter, "dotted"),
        }
    }
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone)]
pub struct BorderItem {
    pub style: BorderStyle,
    #[serde(skip_serializing_if = "Color::is_none")]
    #[serde(default)]
    pub color: Color,
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Clone, Default)]
pub struct Border {
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub diagonal_up: bool,
    #[serde(default = "default_as_false")]
    #[serde(skip_serializing_if = "is_false")]
    pub diagonal_down: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<BorderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<BorderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top: Option<BorderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom: Option<BorderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagonal: Option<BorderItem>,
}

/// A normalized, index-based view of a merged region.
///
/// Merged regions are stored on [`Worksheet::merge_cells`] as A1 range strings
/// (e.g. `"B2:D4"`); `MergeCell` is the typed value the API exposes. It is a
/// value type (never stored) and its shape mirrors
/// [`crate::expressions::types::Area`] minus the sheet.
#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct MergeCell {
    /// Row of the anchor (top-left) cell.
    pub row: i32,
    /// Column of the anchor (top-left) cell.
    pub column: i32,
    /// Number of columns the region spans (>= 1).
    pub width: i32,
    /// Number of rows the region spans (>= 1).
    pub height: i32,
}

/// Information need to show a sheet tab in the UI
/// The color is serialized only if it is not Color::None
#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct SheetProperties {
    pub name: String,
    pub state: String,
    pub sheet_id: u32,
    #[serde(skip_serializing_if = "Color::is_none")]
    #[serde(default)]
    pub color: Color,
}

#[derive(Serialize, Deserialize, Encode, Decode, Debug, PartialEq, Eq, Clone)]
pub struct Theme {
    pub name: String,
    pub dk1: String,
    pub lt1: String,
    pub dk2: String,
    pub lt2: String,
    pub accent1: String,
    pub accent2: String,
    pub accent3: String,
    pub accent4: String,
    pub accent5: String,
    pub accent6: String,
    pub hlink: String,
    pub fol_hlink: String,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            name: "Office".to_string(),
            dk1: "#000000".to_string(),
            lt1: "#FFFFFF".to_string(),
            dk2: "#44546A".to_string(),
            lt2: "#E7E6E6".to_string(),
            accent1: "#4472C4".to_string(),
            accent2: "#ED7D31".to_string(),
            accent3: "#A5A5A5".to_string(),
            accent4: "#FFC000".to_string(),
            accent5: "#5B9BD5".to_string(),
            accent6: "#70AD47".to_string(),
            hlink: "#0563C1".to_string(),
            fol_hlink: "#954F72".to_string(),
        }
    }
}

impl Theme {
    /// Resolves a `theme="N"` attribute (and optional `tint`) to an `#RRGGBB` string.
    /// Applies the OOXML dk/lt swap for indices 0–3.
    pub fn resolve(&self, theme_index: i32, tint: f64) -> String {
        use crate::colors::hex_with_tint_to_rgb;
        let color = match theme_index {
            0 => &self.lt1,
            1 => &self.dk1,
            2 => &self.lt2,
            3 => &self.dk2,
            4 => &self.accent1,
            5 => &self.accent2,
            6 => &self.accent3,
            7 => &self.accent4,
            8 => &self.accent5,
            9 => &self.accent6,
            10 => &self.hlink,
            11 => &self.fol_hlink,
            _ => &self.dk1,
        };
        hex_with_tint_to_rgb(color, tint)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    #[test]
    fn test_is_valid_hex_color() {
        assert!(is_valid_hex_color("#000000"));
        assert!(is_valid_hex_color("#ffffff"));

        assert!(!is_valid_hex_color("000000"));
        assert!(!is_valid_hex_color("ffffff"));

        assert!(!is_valid_hex_color("#gggggg"));

        // Not obvious cases unrecognized as colors
        assert!(!is_valid_hex_color("#ffffff "));
        assert!(!is_valid_hex_color("#fff")); // CSS shorthand
        assert!(!is_valid_hex_color("#ffffff00")); // with alpha channel
    }
}

#[cfg(test)]
mod row_cells_tests {
    use super::{Cell, RowCells};

    fn number(v: f64) -> Cell {
        Cell::NumberCell { v, s: 0 }
    }

    #[test]
    fn row_cells_are_a_map_kept_in_column_order() {
        let mut row = RowCells::new();
        assert!(row.is_empty());
        assert_eq!(row.insert(5, number(5.0)), None);
        assert_eq!(row.insert(2, number(2.0)), None);
        assert_eq!(row.insert(9, number(9.0)), None);
        // a second cell for a column takes the place of the first, which is handed back
        assert_eq!(row.insert(5, number(55.0)), Some(number(5.0)));
        assert_eq!(row.len(), 3);
        assert_eq!(row.keys().copied().collect::<Vec<_>>(), vec![2, 5, 9]);
        assert_eq!(row.get(&5), Some(&number(55.0)));
        assert_eq!(row.get(&3), None);
        assert!(row.contains_key(&9));
        assert!(!row.contains_key(&10));
        assert_eq!(row[&2], number(2.0));
        if let Some(cell) = row.get_mut(&9) {
            *cell = number(99.0);
        }
        assert_eq!(
            row.values().cloned().collect::<Vec<_>>(),
            vec![number(2.0), number(55.0), number(99.0)]
        );
        for (column, cell) in row.iter_mut() {
            if *column == 2 {
                *cell = number(22.0);
            }
        }
        assert_eq!(row.remove(&2), Some(number(22.0)));
        assert_eq!(row.remove(&2), None);
        row.retain(|column, _| *column != 9);
        assert_eq!(row.iter().map(|(c, _)| *c).collect::<Vec<_>>(), vec![5]);

        // Collected from any order; the last cell given for a column stays.
        let collected: RowCells = vec![
            (7, number(1.0)),
            (3, number(2.0)),
            (7, number(3.0)),
            (1, number(4.0)),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            collected.into_iter().collect::<Vec<_>>(),
            vec![(1, number(4.0)), (3, number(2.0)), (7, number(3.0))]
        );
        let mut filled = RowCells::new();
        filled.extend(vec![
            (1, number(4.0)),
            (7, number(1.0)),
            (3, number(2.0)),
            (7, number(3.0)),
        ]);
        let pairs: Vec<(i32, Cell)> = (&filled)
            .into_iter()
            .map(|(column, cell)| (*column, cell.clone()))
            .collect();
        assert_eq!(
            pairs,
            vec![(1, number(4.0)), (3, number(2.0)), (7, number(3.0))]
        );
    }
}
