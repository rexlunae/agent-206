//! Tool argument parsing and dispatch over any [`Host`].
#![forbid(unsafe_code)]

use crate::{
    error::ViewerError,
    host::Host,
    notebook::{self, DEFAULT_MAX_CELLS, MAX_CELLS_LIMIT, ReadOptions},
    pdf::{self, DEFAULT_MAX_PAGES, MAX_PAGES_LIMIT, PdfOptions},
    table::{self, DEFAULT_MAX_ROWS, MAX_ROWS_LIMIT},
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
    let explicit_start = opt_usize_range_opt(args, "start_row", 0, 10_000_000)?;
    let max_rows = opt_usize_range(args, "max_rows", 1, MAX_ROWS_LIMIT, DEFAULT_MAX_ROWS)?;
    let explicit_delim = string_arg(args, "delimiter")
        .map_err(ViewerError::Argument)?
        .map(|raw| table::resolve_delimiter(path, Some(raw)))
        .transpose()?;
    let cursor = string_arg(args, "cursor").map_err(ViewerError::Argument)?;
    let bytes = host.read_file(path)?;
    table::read_with_cursor(
        path,
        &bytes,
        explicit_start,
        max_rows,
        explicit_delim,
        cursor,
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
    Ok(opt_usize_range_opt(args, name, min, max)?.unwrap_or(
        usize::try_from(default).map_err(|_| ViewerError::OutOfRange { name, min, max })?,
    ))
}

fn opt_usize_range_opt(
    args: &Args,
    name: &'static str,
    min: i64,
    max: i64,
) -> Result<Option<usize>, ViewerError> {
    let Some(value) = int_arg(args, name).map_err(ViewerError::Argument)? else {
        return Ok(None);
    };
    if !(min..=max).contains(&value) {
        return Err(ViewerError::OutOfRange { name, min, max });
    }
    usize::try_from(value)
        .map(Some)
        .map_err(|_| ViewerError::OutOfRange { name, min, max })
}
