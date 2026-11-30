//! CRC-32 (IEEE 802.3, the one zlib, PNG and Ethernet use), table-driven.
//!
//! The 256-entry lookup table is computed **at compile time** by a
//! `const fn`: it ends up in the binary's read-only data, with no runtime
//! initialisation and no `lazy_static`. In C++ this is a `constexpr`
//! function filling a `std::array`.

const POLYNOMIAL: u32 = 0xEDB8_8320; // 0x04C11DB7, bit-reversed

const TABLE: [u32; 256] = make_table();

const fn make_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    // `for` loops aren't allowed in const fn (they use the Iterator trait),
    // so plain `while` loops it is.
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ POLYNOMIAL
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Incremental CRC-32: feed pieces with `update`, then `finish`.
#[derive(Debug, Clone, Copy)]
pub struct Crc32(u32);

impl Crc32 {
    pub fn new() -> Self {
        Self(!0)
    }

    pub fn update(mut self, bytes: &[u8]) -> Self {
        for &b in bytes {
            self.0 = TABLE[((self.0 ^ u32::from(b)) & 0xFF) as usize] ^ (self.0 >> 8);
        }
        self
    }

    pub fn finish(self) -> u32 {
        !self.0
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_check_value() {
        // The "check" value every CRC-32 implementation must produce.
        assert_eq!(Crc32::new().update(b"123456789").finish(), 0xCBF4_3926);
    }

    #[test]
    fn incremental_equals_one_shot() {
        let whole = Crc32::new().update(b"hello world").finish();
        let parts = Crc32::new()
            .update(b"hello")
            .update(b" ")
            .update(b"world")
            .finish();
        assert_eq!(whole, parts);
    }

    /// Evaluated by the compiler: if this were wrong, the crate wouldn't build.
    const _: () = assert!(TABLE[1] == 0x7707_3096);
}
