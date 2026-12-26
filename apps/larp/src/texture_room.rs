//! Room in the pool of what the title's texture streaming knows of each
//! texture. The title makes it once at its start, of a fixed count. In a long
//! session, or as a mission loads another part of the world, it can run
//! empty, and the title stops itself at the next take (0x80000003 at
//! +0x3E425DA).
//!
//! The one call that makes it is given a larger count. All that hangs on the
//! count is made from it there and right after: the records, the bits of the
//! free ones, and a lookup table 4,096 entries longer. Indices are 16 bits
//! and the highest few are marks, which bounds the count
//! ([`larp_game::hooks::TexturePool::most`]).

use std::sync::OnceLock;

use larp_game::hooks::TexturePool;
use larp_loader::callhook::Regs;

const SWITCH: &str = "LARP_TEXTURE_ROOM";

static POOL: OnceLock<TexturePool> = OnceLock::new();

/// The count the pool is made with where the title asks for `asked`. One that
/// is larger already is the title's own business, and none stays none.
fn room(pool: &TexturePool, asked: u32) -> u32 {
    if asked == 0 { 0 } else { asked.max(pool.most) }
}

/// Before the maker runs, with its registers: RDX is the count, R8 the size
/// of a record, both u32.
unsafe extern "C" fn making(regs: *mut Regs) {
    let Some(pool) = POOL.get() else { return };
    // SAFETY: the thunk's saved registers, ours until it goes on.
    let regs = unsafe { &mut *regs };
    let asked = regs.rdx as u32;
    let given = room(pool, asked);
    if given == asked {
        tracing::info!("texture records: the title's pool keeps its count of {asked}");
        return;
    }
    regs.rdx = u64::from(given);
    let more = u64::from(given - asked) * u64::from(regs.r8 as u32);
    tracing::info!(
        "texture records: the title's pool holds {given} instead of {asked} ({} KB more, {SWITCH}=0 leaves it)",
        more >> 10
    );
}

/// Has the pool made with more room in the image at `base`.
///
/// # Safety
/// The image is mapped and no title thread runs yet.
pub(crate) unsafe fn install(hash: &str, base: usize) {
    const WITHOUT: &str = "a long session may end as the pool runs empty";
    if larp_core::switch::asked(SWITCH) == Some(false) {
        tracing::info!("texture records: the title's pool as the title makes it ({SWITCH})");
        return;
    }
    let Some(pool) = larp_game::hooks::hooks(hash).and_then(|h| h.texture_pool) else {
        tracing::warn!("texture records: this build's pool is not known: {WITHOUT}");
        return;
    };
    let _ = POOL.set(pool);
    // SAFETY: by contract; the call is compared with the table first.
    if let Err(e) = unsafe { larp_loader::callhook::redirect_call(base + pool.made, base + pool.maker, making) } {
        tracing::warn!("texture records: {e:#}: {WITHOUT}");
    }
}

#[cfg(test)]
mod tests {
    use super::{TexturePool, making, room};
    use larp_loader::callhook::Regs;

    fn pool() -> TexturePool {
        larp_game::hooks::hooks(larp_game::KNOWN_BUILDS[0].blake3).unwrap().texture_pool.unwrap()
    }

    #[test]
    fn every_index_of_the_pool_and_of_its_table_stays_under_the_marks() {
        let p = pool();
        assert!(p.most > p.stock);
        // An index is a u16; 0xFFFE is the mark of an empty pool, the lowest known.
        assert!(p.most + p.table_more <= 0xFFFE);
        // Twice the stock, or more, would not.
        assert!(p.stock * 2 > 0xFFFE);
    }

    #[test]
    fn a_smaller_count_is_raised_and_no_count_is_lowered() {
        let p = pool();
        for asked in [1, p.stock, 59_999] {
            assert_eq!(room(&p, asked), 60_000);
        }
        for kept in [0, 60_000, 60_001, u32::MAX] {
            assert_eq!(room(&p, kept), kept);
        }
    }

    /// The registers of the title's call: the count is changed, all of its
    /// register, and nothing else.
    #[test]
    fn the_maker_is_given_the_larger_count() {
        let _ = super::POOL.set(pool());
        let mut regs =
            Regs { r11: 1, r10: 2, r9: 3, r8: 16, rdx: 0xAB_0000_9C40, rcx: 5, rax: 6, flags: 7, ret: 8 };
        // SAFETY: registers of the test's own.
        unsafe { making(&mut regs) };
        assert_eq!(regs.rdx, 60_000);
        assert_eq!((regs.r11, regs.r10, regs.r9, regs.r8), (1, 2, 3, 16));
        assert_eq!((regs.rcx, regs.rax, regs.flags, regs.ret), (5, 6, 7, 8));
        regs.rdx = 0xAB_0000_EA61;
        // SAFETY: as above.
        unsafe { making(&mut regs) };
        assert_eq!(regs.rdx, 0xAB_0000_EA61);
    }

    #[test]
    fn the_call_and_the_maker_are_those_of_the_tables_bytes() {
        let p = pool();
        // E8 2A 4A D9 FF at +0x5DC1061.
        assert!(larp_loader::callhook::is_call_to(&[0xE8, 0x2A, 0x4A, 0xD9, 0xFF], p.made, p.maker));
    }
}
