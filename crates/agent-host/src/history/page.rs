//! The bytes of a page of SQLite that hold nothing. See https://sqlite.org/fileformat2.html#b_tree_pages.

use std::ops::Range;

const FILE_HEADER: usize = 100;
const PAGE_NUMBER: usize = 4;
/// A free block has the place of the next one and its own size.
const BLOCK_HEADER: usize = 4;
const SMALLEST_CELL: usize = 4;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    IndexInterior,
    TableInterior,
    IndexLeaf,
    TableLeaf,
}

/// What a b-tree page says about itself.
#[derive(Debug, Default, PartialEq)]
pub struct Layout {
    pub unused: Vec<Range<usize>>,
    pub overflows: Vec<Overflow>,
}

/// The part of a row that does not fit on its page is in a chain of other pages.
#[derive(Debug, PartialEq)]
pub struct Overflow {
    pub first: u32,
    pub bytes: usize,
}

/// Returns nothing if the page is not exactly as SQLite describes it. Then nobody must write into it.
/// `usable` is the size of a page without the part that extensions of SQLite reserve.
pub fn layout(page: &[u8], number: u32, usable: usize) -> Option<Layout> {
    let page = page.get(..usable)?;
    let header = if number == 1 { FILE_HEADER } else { 0 };
    let kind = match page.get(header)? {
        2 => Kind::IndexInterior,
        5 => Kind::TableInterior,
        10 => Kind::IndexLeaf,
        13 => Kind::TableLeaf,
        _ => return None,
    };
    let is_interior = matches!(kind, Kind::IndexInterior | Kind::TableInterior);
    let pointers = header + if is_interior { 12 } else { 8 };
    let cells = pointers..pointers + 2 * two_bytes(page, header + 3)?;
    let content = match two_bytes(page, header + 5)? {
        0 => 65536,
        start => start,
    };
    if cells.end > content || content > usable {
        return None;
    }

    let mut layout = Layout::default();
    let mut used = Vec::new();
    for pointer in cells.clone().step_by(2) {
        let start = two_bytes(page, pointer)?;
        let (size, overflow) = cell(page, start, kind)?;
        used.push(start..start + size);
        layout.overflows.extend(overflow);
    }
    let mut free = 0;
    let mut block = two_bytes(page, header + 1)?;
    while block != 0 {
        let (next, size) = (two_bytes(page, block)?, two_bytes(page, block + 2)?);
        if size < BLOCK_HEADER || (next != 0 && next < block + size) {
            return None;
        }
        used.push(block..block + BLOCK_HEADER);
        free += size - BLOCK_HEADER;
        block = next;
    }

    used.sort_by_key(|part| part.start);
    layout.unused.push(cells.end..content);
    let mut end = content;
    for part in used {
        if part.start < end || part.end > usable {
            return None;
        }
        layout.unused.push(end..part.start);
        end = part.end;
    }
    layout.unused.push(end..usable);
    // The page counts its unused bytes too. Another sum means that a cell was not read right.
    let fragments = usize::from(*page.get(header + 7)?);
    let counted = content - cells.end + free + fragments;
    if layout.unused.iter().map(ExactSizeIterator::len).sum::<usize>() != counted {
        return None;
    }
    layout.unused.retain(|part| !part.is_empty());
    Some(layout)
}

/// The size of a cell on its page.
fn cell(page: &[u8], start: usize, kind: Kind) -> Option<(usize, Option<Overflow>)> {
    let mut at = start;
    if matches!(kind, Kind::IndexInterior | Kind::TableInterior) {
        at += PAGE_NUMBER;
    }
    if kind == Kind::TableInterior {
        varint(page, &mut at)?;
        return Some((at - start, None));
    }
    let payload = usize::try_from(varint(page, &mut at)?).ok()?;
    if kind == Kind::TableLeaf {
        varint(page, &mut at)?;
    }
    let usable = page.len();
    let most = if kind == Kind::TableLeaf { usable - 35 } else { (usable - 12) * 64 / 255 - 23 };
    if payload <= most {
        return Some(((at - start + payload).max(SMALLEST_CELL), None));
    }
    let least = (usable - 12) * 32 / 255 - 23;
    let wanted = least + (payload - least) % (usable - PAGE_NUMBER);
    let here = if wanted <= most { wanted } else { least };
    let first = page_number(page, at + here)?;
    Some((at - start + here + PAGE_NUMBER, Some(Overflow { first, bytes: payload - here })))
}

fn varint(page: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0;
    for index in 0..9 {
        let byte = u64::from(*page.get(*at)?);
        *at += 1;
        if index == 8 {
            return Some(value << 8 | byte);
        }
        value = value << 7 | byte & 0x7f;
        if byte < 0x80 {
            break;
        }
    }
    Some(value)
}

fn two_bytes(page: &[u8], at: usize) -> Option<usize> {
    let bytes = page.get(at..at + 2)?;
    Some(u16::from_be_bytes(bytes.try_into().ok()?).into())
}

pub fn page_number(page: &[u8], at: usize) -> Option<u32> {
    let bytes = page.get(at..at + PAGE_NUMBER)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: usize = 512;

    /// A leaf of a table with two rows and a free block between them.
    fn leaf() -> Vec<u8> {
        let mut page = vec![0; SIZE];
        page[..12].copy_from_slice(&[13, 1, 240, 0, 2, 1, 230, 2, 1, 250, 1, 230]);
        // 8 bytes with the numbers 6 and 1, then 2 lost bytes.
        page[486..488].copy_from_slice(&[6, 2]);
        page[496..500].copy_from_slice(&[0, 0, 0, 10]);
        page[506..508].copy_from_slice(&[4, 1]);
        page
    }

    #[test]
    fn finds_what_is_unused() {
        let layout = layout(&leaf(), 9, SIZE).unwrap();
        assert_eq!(layout.unused, [12..486, 494..496, 500..506]);
        assert_eq!(layout.overflows, []);
    }

    #[test]
    fn does_not_touch_a_page_that_it_does_not_understand() {
        for (place, byte) in
            [(0, 0), (0, 1), (2, 250), (3, 2), (4, 3), (5, 3), (7, 3), (9, 240), (486, 7), (499, 9), (499, 3)]
        {
            let mut page = leaf();
            page[place] = byte;
            assert_eq!(layout(&page, 9, SIZE), None, "{byte} at {place}");
        }
        assert_eq!(layout(&leaf(), 1, SIZE), None, "the first page has another place for this");
        assert_eq!(layout(&leaf()[..200], 9, SIZE), None);
    }
}
