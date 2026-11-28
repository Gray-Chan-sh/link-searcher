//! Shared pagination limits for HTTP / CLI / MCP callers.
//!
//! Every entry point validates before computing offsets so an absurd `page`
//! can never overflow `usize` or turn into a huge DB scan.

pub const MAX_PAGE: usize = 1000;
pub const MAX_PAGE_SIZE: usize = 1000;
pub const MAX_OFFSET: usize = 100_000;
pub const MAX_SEARCH_WINDOW: usize = 50_000;

/// Validate a 1-based page + page size and return the row offset.
pub fn checked_offset(page: usize, page_size: usize) -> Result<usize, String> {
    if page == 0 || page > MAX_PAGE {
        return Err(format!("page 超出允许范围 (1..={MAX_PAGE})"));
    }
    if page_size == 0 || page_size > MAX_PAGE_SIZE {
        return Err(format!("page_size 超出允许范围 (1..={MAX_PAGE_SIZE})"));
    }
    let offset = (page - 1)
        .checked_mul(page_size)
        .ok_or_else(|| "分页参数溢出".to_string())?;
    if offset > MAX_OFFSET {
        return Err(format!("分页偏移过大（最大 {MAX_OFFSET}）"));
    }
    Ok(offset)
}

/// Validate a search window (`page * page_size`) against the Tantivy collector cap.
pub fn checked_search_window(page: usize, page_size: usize) -> Result<usize, String> {
    if page == 0 || page > MAX_PAGE {
        return Err(format!("page 超出允许范围 (1..={MAX_PAGE})"));
    }
    if page_size == 0 || page_size > MAX_PAGE_SIZE {
        return Err(format!("page_size 超出允许范围 (1..={MAX_PAGE_SIZE})"));
    }
    let window = page
        .checked_mul(page_size)
        .ok_or_else(|| "分页参数溢出".to_string())?;
    if window > MAX_SEARCH_WINDOW {
        return Err(format!(
            "分页窗口过大（page*page_size 最大 {MAX_SEARCH_WINDOW}）"
        ));
    }
    Ok(window)
}

#[cfg(test)]
mod tests {
    use super::{checked_offset, checked_search_window};

    #[test]
    fn offsets_are_bounded_and_overflow_safe() {
        assert_eq!(checked_offset(1, 50).unwrap(), 0);
        assert_eq!(checked_offset(3, 50).unwrap(), 100);
        assert!(checked_offset(0, 50).is_err());
        assert!(checked_offset(1001, 1).is_err());
        assert!(checked_offset(1, 0).is_err());
        assert!(checked_offset(usize::MAX, 2).is_err());
        assert!(checked_offset(1000, 1000).is_err());
    }

    #[test]
    fn search_window_is_bounded() {
        assert_eq!(checked_search_window(1000, 50).unwrap(), 50_000);
        assert!(checked_search_window(1001, 1).is_err());
        assert!(checked_search_window(1000, 51).is_err());
        assert!(checked_search_window(usize::MAX, 1).is_err());
    }
}
