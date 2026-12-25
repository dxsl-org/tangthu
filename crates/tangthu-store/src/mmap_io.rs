//! Isolated read-only `memmap2` + zero-copy Apache Arrow Feather v2 decoder.
//!
//! This is the **ONLY** module in the entire `tangthu` workspace permitted to use `unsafe`.
//! Safety invariant: all `.arrow` files are write-once immutable snapshots written to `.tmp`,
//! fsynced, and atomically swapped via rename — never truncated or overwritten in-place while mapped.

#![allow(unsafe_code)]

use crate::error::StoreError;
use arrow_array::RecordBatch;
use arrow_buffer::Buffer;
use arrow_ipc::reader::FileDecoder;
use memmap2::Mmap;
use std::fs::OpenOptions;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::Arc;

/// Read-only memory-mapped immutable Arrow Feather v2 file backed by an `Arc<Mmap>`.
#[derive(Clone, Debug)]
pub struct MmapArrowFile {
    mmap: Arc<Mmap>,
}

impl MmapArrowFile {
    /// Maps an existing uncompressed Arrow Feather v2 file read-only with Windows delete-sharing
    /// enabled (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`).
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0x07);
        }
        let file = opts.open(path)?;
        // SAFETY: `.arrow` snapshot files are write-once immutable (compaction writes a fresh
        // `.tmp` file, calls `sync_all`, and swaps atomically without modifying mapped files).
        let mmap = unsafe { Mmap::map(&file)? };
        Ok(Self {
            mmap: Arc::new(mmap),
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.mmap[..]
    }

    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.mmap)
    }

    /// Creates a zero-copy `arrow_buffer::Buffer` owning an `Arc<Mmap>` clone without copying bytes.
    pub fn to_zero_copy_buffer(&self) -> Buffer {
        let len = self.mmap.len();
        if len == 0 {
            return Buffer::from(&[] as &[u8]);
        }
        let owner = Arc::clone(&self.mmap);
        let ptr = NonNull::new(owner.as_ptr() as *mut u8)
            .expect("non-empty mmap pointer is always non-null");
        // SAFETY: `owner: Arc<Mmap>` keeps the read-only memory mapping alive for the entire
        // lifetime of the `Buffer` and every zero-copy slice derived from it.
        unsafe { Buffer::from_custom_allocation(ptr, len, owner) }
    }

    /// Decodes all `RecordBatch`es from this uncompressed Feather v2 file with zero buffer copies.
    pub fn read_batches_zero_copy(&self) -> Result<Vec<RecordBatch>, StoreError> {
        let bytes = self.as_bytes();
        // Feather v2 layout: [6B ARROW1][2B pad][...][footer][4B footer_len][6B ARROW1]
        if bytes.len() < 16 || &bytes[..6] != b"ARROW1" || &bytes[bytes.len() - 6..] != b"ARROW1" {
            return Err(StoreError::InvalidData(
                "file is not a valid Arrow IPC Feather v2 file".to_string(),
            ));
        }
        let footer_len_pos = bytes.len() - 10;
        let footer_len = u32::from_le_bytes(
            bytes[footer_len_pos..footer_len_pos + 4]
                .try_into()
                .map_err(|_| StoreError::InvalidData("truncated Arrow footer length".into()))?,
        ) as usize;
        if footer_len > footer_len_pos {
            return Err(StoreError::InvalidData(
                "corrupted Arrow footer length".to_string(),
            ));
        }
        let footer_start = footer_len_pos - footer_len;
        let footer = arrow_ipc::root_as_footer(&bytes[footer_start..footer_len_pos])
            .map_err(|e| StoreError::InvalidData(format!("invalid Arrow footer: {e}")))?;

        let schema = Arc::new(arrow_ipc::convert::try_fb_to_schema(
            footer
                .schema()
                .ok_or_else(|| StoreError::InvalidData("Arrow footer missing schema".into()))?,
        )?);
        let mut decoder = FileDecoder::new(schema, footer.version());
        let root_buf = self.to_zero_copy_buffer();

        if let Some(dicts) = footer.dictionaries() {
            for block in dicts.iter() {
                let offset = block.offset() as usize;
                let total_len = (block.metaDataLength() as usize) + (block.bodyLength() as usize);
                let slice = root_buf.slice_with_length(offset, total_len);
                decoder.read_dictionary(block, &slice)?;
            }
        }

        let mut batches = Vec::new();
        if let Some(blocks) = footer.recordBatches() {
            for block in blocks.iter() {
                let offset = block.offset() as usize;
                let total_len = (block.metaDataLength() as usize) + (block.bodyLength() as usize);
                let slice = root_buf.slice_with_length(offset, total_len);
                if let Some(batch) = decoder.read_record_batch(block, &slice)? {
                    batches.push(batch);
                }
            }
        }
        Ok(batches)
    }
}
