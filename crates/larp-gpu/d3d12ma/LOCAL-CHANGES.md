# Local changes to D3D12 Memory Allocator

`D3D12MemAlloc.h` and `D3D12MemAlloc.cpp` are AMD's D3D12 Memory Allocator 3.3.0 as released, with the changes below. Each one is marked `larp:` in the code. `shim.cpp` is ours and is not part of the release. To update the allocator, take the new release and apply these changes again.

## Empty blocks stay until the layer releases them

Upstream keeps at most one completely empty block per block vector and deletes the others in `BlockVector::Free`. It also deletes a block that empties while the process is over the system's budget, and deletes an empty last block when another block frees a piece.

Here, with empty blocks kept (a switch: see the last section), `BlockVector::Free` never deletes a block. The title can read a freed texture seconds after it destroyed it, and when the heap had already been released the device was removed. The layer releases empty blocks itself, once a frame, through the pool functions below (`shim.cpp` `larp_d3d12ma_keep_empty`).

What changed in `BlockVector`:

- `m_HasEmptyBlock` became `m_EmptyBlockCount`, the number of empty blocks now. `CreateBlock` and `Free` raise it, and `CommitAllocationRequest` lowers it when an empty block takes a piece. `GetEmptyBlockCount` reads it without a pass over the blocks.
- `NormalBlock::m_EmptySinceMs` is the `GetTickCount64()` time at which the block last became empty. `CreateBlock` and `Free` set it.
- `FindOldestEmptyBlock` finds the block that has been empty the longest. `GetOldestEmptySince` reads its time under the read lock, and `ReleaseOldestEmptyBlock` rechecks the minimum empty age and deletes the oldest eligible block under the write lock (the heap itself is released after the lock), never below the vector's minimum block count.

The same holds in the allocator's default pools, which the layer does not use: with empty blocks kept, an empty block there is never released. Defragmentation is not used by the layer and was not changed.

## Pool functions

`Pool` has three public functions that call the block vector's: `GetEmptyBlockCount`, `GetOldestEmptySince` and `ReleaseOldestEmptyBlock`. They are declared in `D3D12MemAlloc.h` with a `larp:` note.

## TLSF search for a larger free block

In `BlockMetadata_TLSF::CreateAllocationRequest`, `nextListIndex` and `prevListIndex` start at `m_ListsCount`, not 0 as released: VulkanMemoryAllocator's fix 59734bb (its issue #343) for the same function. Results are the same; a heap with no room says so at once instead of walking every free block of the heap.

## Texture pressure maintenance

The block vector counts pending placed bytes from `Allocation::LarpLeaving` until
`Free`, including GPU retirement. Its revision changes on allocation, return and
drain selection under the existing lock. `Pool::LarpState`, `LarpSparse` and
`LarpDrain` expose copied counts and heap identities. A block selected for draining
is tried after other blocks, before growing. Emptying or reusing it clears the mark.
The existing empty block release policy still applies.

## Do not refill a retiring block first

Track leaving bytes per block under the pool lock. Prefer partially occupied
blocks with surviving pieces, then wholly retiring blocks, empty blocks and
explicit drains. Every pass uses normal placement and alignment checks.
Leaving bytes remain allocated until Free.

## Live compaction of sparse streamed texture heaps

`Pool::LarpSparseLive` snapshots sparse non-draining blocks as `(heap, taken, retiring)`
triples under the pool read lock. `Pool::LarpAllocateNonDraining` calls
`BlockVector::AllocatePage(..., skipDraining = true)` with `ALLOCATION_FLAG_NEVER_ALLOCATE`
so relocation targets only pack into existing partially occupied blocks with surviving
pieces (skipping draining, cold, empty, and wholly-retiring blocks, never growing the pool).
`Pool::LarpUndrain` clears an explicit drain mark if compaction aborts before emptying
the block, and `Pool::LarpIsDraining` reports whether a block still holds its drain mark
(used to stop compaction when a last-resort normal placement reused the draining block).

## Keeping empty blocks is a switch

`Allocator::LarpSetKeepEmptyBlocks` (per allocator, off by default; `larp_d3d12ma_set_keep_empty` in `shim.cpp`) turns the behaviour above on. The layer turns it on for an Intel adapter only. Off, `BlockVector::Free` is upstream's: at most one completely empty block, the others deleted as they empty or when the budget is exceeded.
