//! Tool argument parsing and dispatch over any [`Host`].
#![forbid(unsafe_code)]

use crate::{
    error::ViewerError,
    host::Host,
    notebook::{self, DEFAULT_MAX_CELLS, MAX_CELLS_LIMIT, ReadOptions},
    pdf::{self, DEFAULT_MAX_PAGES, MAX_PAGES_LIMIT, PdfOptions},
    table::{self, DEFAULT_MAX_ROWS, MAX_ROWS_LIMIT, TableOptions},
};
use a206_extension_sdk::{Args, bool_arg, int_arg, string_arg};

pub fn notebook_read(host: &mut impl Host, args: &Args) -> Result<String, ViewerError> {
    let path = required_str(args, "path")?;
    let start_cell = opt_usize_range(args, "start_cell", 0, 1_000_000, 0)?;
    let max_cells = opt_usize_range(args, "max_cells", 1, MAX_CELLS_LIMIT, DEFAULT_MAX_CELLS)?;
    let include_outputs = bool_arg(args, "include_outputs")
        .map_err(ViewerError::Argument)?
        .unwrap_or(true);
    let bytes = host.read_file(path)?;
    notebook::read(
        path,
        &bytes,
        ReadOptions {
            start_cell,
            max_cells,
            include_outputs,
        },
    )
}

pub fn notebook_outline(host: &mut impl Host, args: &Args) -> Result<String, ViewerError> {
    let path = required_str(args, "path")?;
    let bytes = host.read_file(path)?;
    notebook::outline(path, &bytes)
}

pub fn table_read(host: &mut impl Host, args: &Args) -> Result<String, ViewerError> {
    let path = required_str(args, "path")?;
    let start_row = opt_usize_range(args, "start_row", 0, 10_000_000, 0)?;
    let max_rows = opt_usize_range(args, "max_rows", 1, MAX_ROWS_LIMIT, DEFAULT_MAX_ROWS)?;
    let explicit_delim = string_arg(args, "delimiter").map_err(ViewerError::Argument)?;
    let delimiter = table::resolve_delimiter(path, explicit_delim)?;
    let bytes = host.read_file(path)?;
    table::read(
        path,
        &bytes,
        TableOptions {
            start_row,
            max_rows,
            delimiter,
        },
    )
}

pub fn pdf_read(host: &mut impl Host, args: &Args) -> Result<String, ViewerError> {
    let path = required_str(args, "path")?;
    let start_page = opt_usize_range(args, "start_page", 1, 100_000, 1)?;
    let max_pages = opt_usize_range(args, "max_pages", 1, MAX_PAGES_LIMIT, DEFAULT_MAX_PAGES)?;
    let bytes = host.read_file(path)?;
    pdf::read(
        path,
        &bytes,
        PdfOptions {
            start_page,
            max_pages,
        },
    )
}

fn required_str<'a>(args: &'a Args, name: &'static str) -> Result<&'a str, ViewerError> {
    let value = string_arg(args, name)
        .map_err(ViewerError::Argument)?
        .ok_or(ViewerError::Missing(name))?;
    if value.trim().is_empty() {
        return Err(ViewerError::Missing(name));
    }
    Ok(value)
}

fn opt_usize_range(
    args: &Args,
    name: &'static str,
    min: i64,
    max: i64,
    default: i64,
) -> Result<usize, ViewerError> {
    let value = int_arg(args, name)
        .map_err(ViewerError::Argument)?
        .unwrap_or(default);
    if !(min..=max).contains(&value) {
        return Err(ViewerError::OutOfRange { name, min, max });
    }
    usize::try_from(value).map_err(|_| ViewerError::OutOfRange { name, min, max })
}
