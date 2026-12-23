//! A size budget on the bytes read of one ELF file. A crafted file, often sparse so it costs no
//! disk, can name a symbol or section header table of gigabytes, which `ReadCache` would allocate whole and
//! the agent would run out of memory on every restart.

use std::{cell::Cell, ops::Range};

use object::{
    ReadRef,
    read::{ReadCache, ReadCacheOps},
};

/// Largest single table read: the largest seen in real binaries is about 41 MB (pandoc's `.dynstr`).
pub const MAX_READ: u64 = 128 << 20;
/// Bytes read of one file in total, counting a repeated read again. Fuzz builds are many times slower.
pub const MAX_TOTAL: u64 = if cfg!(fuzzing) { 4 << 20 } else { 256 << 20 };

/// The bytes left to read of one file; hand `over(&cache)` to `object` in place of `&cache`.
pub struct Budget(Cell<u64>);

impl Default for Budget {
    fn default() -> Self {
        Self(Cell::new(MAX_TOTAL))
    }
}

impl Budget {
    pub fn over<'a, R: ReadCacheOps>(&'a self, cache: &'a ReadCache<R>) -> Capped<'a, R> {
        Capped {
            cache,
            budget: self,
        }
    }

    /// Take a read of `size` bytes from the budget; an error if it is too large or more than is left.
    pub(crate) fn spend(&self, size: u64) -> Result<(), ()> {
        let left = self.0.get().checked_sub(size).ok_or(())?;
        if size > MAX_READ {
            return Err(());
        }
        self.0.set(left);
        Ok(())
    }
}

pub struct Capped<'a, R: ReadCacheOps> {
    cache: &'a ReadCache<R>,
    budget: &'a Budget,
}

// Manual impls: a derive would require `R: Copy`, which a file is not.
impl<R: ReadCacheOps> Clone for Capped<'_, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R: ReadCacheOps> Copy for Capped<'_, R> {}

impl<'a, R: ReadCacheOps> ReadRef<'a> for Capped<'a, R> {
    fn len(self) -> Result<u64, ()> {
        self.cache.len()
    }

    fn read_bytes_at(self, offset: u64, size: u64) -> Result<&'a [u8], ()> {
        self.budget.spend(size)?;
        self.cache.read_bytes_at(offset, size)
    }

    // `ReadCache` reads at most 4 KB past `range.start` looking for the delimiter.
    fn read_bytes_at_until(self, range: Range<u64>, delimiter: u8) -> Result<&'a [u8], ()> {
        let bytes = self.cache.read_bytes_at_until(range, delimiter)?;
        self.budget.spend(bytes.len() as u64)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn reads_past_the_single_or_total_limit_fail_without_allocating() {
        let cache = ReadCache::new(Cursor::new(vec![0u8; 64]));
        let budget = Budget::default();
        let capped = budget.over(&cache);
        assert_eq!(capped.read_bytes_at(0, 16), Ok(&[0u8; 16][..]));
        // Past the file's end, so `ReadCache` itself would also refuse; the size check comes first.
        assert_eq!(capped.read_bytes_at(0, MAX_READ + 1), Err(()));
        budget.0.set(8);
        assert_eq!(capped.read_bytes_at(0, 16), Err(()));
        assert_eq!(capped.read_bytes_at(0, 8), Ok(&[0u8; 8][..]));
        assert_eq!(capped.read_bytes_at(0, 1), Err(()));
    }
}
