# Cross-pool CPU worker pressure and admission

**Status:** telemetry-first architecture proposal. This change observes existing pools; it does not change worker counts, scheduling priority, affinity, or admission.

## Executive summary

LARP has several CPU-heavy worker domains whose limits are selected independently. Each pool has sensible local controls, but there is no process-wide snapshot of how many workers are simultaneously awake, queued, or executing. Consequently, the sum of local limits can exceed the effective CPU capacity during overlapping pipeline compilation, list translation, streaming, DirectStorage, and shadow work.

That is a hypothesis, not a proven bottleneck. A global semaphore or hard worker cap would be premature: it could starve frame-critical work, block a worker while it holds a task, or deadlock when work waits on another queue or GPU fence.

The first step is low-overhead observability using existing diagnostics infrastructure. The telemetry added here reports:
- generic WorkQueue pool queue depth, awake/sleeping workers, claimed helpers, capacity and wake backlog;
- deferred-list translation queue depth, currently translating workers and successfully started workers.

Existing shadow and DirectStorage diagnostics remain the sources for those pools. Pipeline permit diagnostics are already being developed separately in [PR #420](https://github.com/larpcitybackup/larp/pull/420). No global admission policy is introduced until captures demonstrate simultaneous CPU pressure.

## Current worker architecture

| Pool / subsystem | Current sizing and controls | Existing observability | Initial treatment |
|---|---|---|---|
| Deferred GPU-list translation - crates/larp-gpu/src/list/thin.rs | Default is logical CPUs minus two, clamped to 1-10 when at most 12 logical CPUs and 1-8 above 12. LARP_THIN_THREADS overrides up to 32. LARP_THIN_CAP_16T=1 caps the 14-16 logical-CPU case at six. The workers are deliberately unbound and use the full available count, not the faster-core mask. | Queue length and configured count existed; actual active translations were not exposed. This change adds per-worker activity slots in diagnostics builds. | Keep this path frame-critical. Measure it; do not put it behind a background-work cap. |
| Generic WorkQueue - crates/larp-gpu/src/work_queue.rs | Used by MIPS-ahead work, texture events and pool-heap eviction. pool_workers_for uses (logical_cpus / 4).clamp(1, max_workers). LARP_LOW_CPU_GUARD defaults on at eight or fewer logical CPUs and limits guarded pools to at most two workers. | The queue already tracks queued items, awake workers, sleeping workers, claimed helpers, capacity and wake backlog under its existing mutex. These values were not exposed as periodic pool snapshots. This change reports them without adding per-item atomics. | Reuse the existing queue state. Do not add a second counter or a new worker thread. |
| Pipeline / PSO construction - crates/larp-gpu/src/pipeline/make.rs | LARP_PRELOAD_THREADS (also supported through LARP_PRELOAD_CPU / settings) selects the count. The automatic CPU target is approximately three quarters of logical CPUs, clamped to 2-24, then constrained by RAM and vendor policy. RAM caps are 4 workers at up to 16 GiB, 6 up to 24 GiB, 12 up to 32 GiB, 16 below 60 GiB, and 24 at 60 GiB or more; unknown RAM uses eight. Explicit settings take precedence. | [PR #420](https://github.com/larpcitybackup/larp/pull/420) is already adding refused-permit and first-use budget-miss diagnostics. | Do not duplicate or edit the active PR. Correlate its counters with the new pool snapshots after it lands. |
| DirectStorage - crates/larp-hle/src/modules/dstorage.rs | Default worker count is the lower of logical CPU count and a RAM cap: 4 at up to 16 GiB, 6 up to 24 GiB, 12 up to 32 GiB, 16 up to 64 GiB, and 24 above 64 GiB; unknown RAM uses eight. Explicit LARP_DSTORAGE_WORKERS is clamped to 1-64 and intentionally bypasses the RAM cap. | The module already has queue-depth/running statistics and registers a periodic report through larp_gpu::on_report. | Reuse the existing report. Do not change the memory-aware sizing in this step. |
| Wide shadow workers - crates/larp-gpu/src/shadow.rs | Default total is approximately logical CPUs / 4, clamped to 2-6. A separate frame-CPU split controls bound and unbound workers; LARP_SHADOW_HYBRID_WORKERS affects placement, not the global process budget. | Existing per-worker counters track work, elapsed time and idle time; wide_stats is already included in host diagnostics. | Preserve the frame-CPU split. Reuse its counters rather than instrumenting the pool again. |
| Title subrender recording - apps/larp/src/subrender.rs and apps/larp/src/subrender/schedule.rs | The supported build's built-in count is eight. Fast defaults set LARP_SUBRENDER_WORKERS=5. LARP_SUBRENDER_WORKERS=auto uses fast physical-core count and L3 topology within process affinity. LARP_REA_SCHED changes task scheduling, not the pool's process-wide CPU budget. | Worker count is logged at startup; the scheduling experiment has its own queue/budget state. | Treat these as title/frame-critical workers. Preserve topology-aware placement and reserve their capacity. |
| Audio, input and D3D driver threads | Audio/XMA and input have distinct latency/priority requirements. driverthreads.rs and affinity.rs already adjust driver priority and CPU sets around pipeline work. | Subsystem-specific diagnostics and OS-level thread information. | Exclude real-time audio/input and driver-owned threads from a first background admission policy. Do not override their priority or affinity. |

The controls above are intentionally local. There is no single LARP_CPU_WORKERS setting or process-wide active-worker budget in the current source. A local cap on one pool therefore does not prove that the combined pools are below the machine's effective CPU capacity.

## Telemetry added by this change

### Generic worker queues

The queue already maintains the state needed for a useful snapshot. The new diagnostics-only snapshot reports:

- queued: number of queued work items;
- awake: QueueState.active; this includes helpers that have been claimed but have not yet started running;
- sleeping: sleeping lead plus sleeping helpers;
- claimed_helpers: helpers claimed for wake-up and not up yet (a subset of awake). A claimed lead is counted in awake only;
- seats_taken: awake + sleeping, the threads that have entered the pool's loop. One still in the pool's start function is not in it;
- capacity and wake_backlog: the pool's existing queue policy.

The distinction matters: awake is a pool scheduling state, not a CPU-utilization counter. It must not be interpreted as the number of cores currently executing instructions.

Pools register weak references once at creation. The report snapshots each live pool under its existing queue mutex, releases the registry lock before taking queue snapshots, and runs through the existing periodic on_report callback. No new thread is created, no pool lifetime is extended, and no per-item atomic is added.

### Deferred-list translation

The translator pool now reports:
- started: successfully started worker count;
- pool_workers_translating: workers of the pool currently inside recording.run_guarded(), their waits for locks and the driver included. Recordings a title thread translates itself are not counted;
- queued: pending recordings in the ready queue.

The three are read one after the other, and each pool is read on its own. One report is therefore no picture of a single moment; a claim that pools overlap needs a matching ETW capture.

The active flags are per-worker, cache-line aligned atomics, compiled only with the existing diagnostics feature. A guard clears each flag even if translation unwinds. This is not a shared global hot-path counter and adds no instrumentation to normal non-diagnostics builds.

### Existing sources to correlate

- Shadow: shadow::wide_stats already reports per-worker work/elapsed/idle counters.
- DirectStorage: its stats::report callback already reports queue/running state.
- Pipeline: use the diagnostics in active [PR #420](https://github.com/larpcitybackup/larp/pull/420); do not duplicate them.
- Generic pools: this change adds snapshots for every pool created through work_queue::spawn_pool, including MIPS-ahead, texture events and pool-heap eviction.

The reports are diagnostic snapshots, not performance claims. They are useful only when correlated with OS-level runnable-thread and frame-time data.

## Why a global semaphore is not the first implementation

A naive process-wide semaphore has several failure modes:

1. A worker can pop a frame-critical task and then block waiting for a permit held by background work.
2. A task may hold a permit while waiting on another queue, a GPU fence, or a host/OS call. If the awaited work also needs a permit, the system can deadlock.
3. A single FIFO permit gate can let background compilation consume capacity needed by list translation or frame submission.
4. Reducing a pool's worker count at startup is not enough when pools are created lazily and independently.
5. The title subrender pool and driver affinity logic already use topology-aware placement. A logical-CPU-only budget could undo that work.

No permit may be held across a blocking wait, queue dependency, GPU fence, or host/OS call. Any future admission API must make that rule explicit and must defer/requeue work rather than park an OS worker while holding a task.

## Topology and affinity are hard constraints

The canonical placement policy is larp-hle/modules/placement.rs, not a generic CPU-count helper. It exposes fast_core_count(), L3-domain information and driver_thread_cpu_sets(), and supports LARP_CORES placement modes (fast, ccd, title and free). The selected mode and the process's allowed CPU sets change the effective capacity available to each class of work.

Related code already consumes that topology:
- apps/larp/src/subrender.rs uses fast_core_count() and L3 topology for LARP_SUBRENDER_WORKERS=auto.
- crates/larp-gpu/src/driverthreads.rs restricts D3D12 runtime background threads to CPU sets selected by placement.
- crates/larp-gpu/src/affinity.rs is a specialized native-NVIDIA/X3D preload placement path for unequal L3 domains; it is not a general-purpose scheduler.
- WorkQueue, deferred-list translation and DirectStorage still use their own logical-CPU or local sizing policies.

Architecture implication: any future admission manager must derive capacity from the active placement mode and effective process CPU sets, not just available_parallelism(). A promising direction is a topology-aware budget with separate fast-core and background/other-core capacity, reserving fast-core headroom for title recording and frame-critical GPU work while dispatching deferrable compilation/streaming work to background capacity first. L3-domain constraints should be preserved for pools that already use them.

The manager should grant or defer concurrency; it should not rewrite thread affinity or overwrite CPU sets already assigned by placement, driverthreads or the X3D preload path. Exact class mappings and quota sizes need measurements on AMD X3D, Intel hybrid, homogeneous desktop CPUs and restricted process CPU sets before implementation.

## Crate boundary for a future budget

The dependency direction is: larp-core is a leaf; larp-gpu depends on larp-core; larp-hle depends on larp-core and larp-gpu; apps/larp depends on both larp-gpu and larp-hle. larp-gpu must not import placement from larp-hle because that would create a dependency cycle.

If a shared permit primitive is introduced, put only the dependency-free primitive (class counters and non-blocking try_acquire/release) in larp-core or another leaf crate. Keep topology discovery and quota policy in the app/placement layer, which initializes the primitive from the active LARP_CORES mode and effective CPU sets. larp-gpu and larp-hle can then consume the same primitive without a dependency cycle. This also keeps Windows topology discovery out of worker hot paths.

## Existing admission precedent: the pipeline queue

Pipeline construction already has a more careful admission mechanism than a simple semaphore in crates/larp-gpu/src/pipeline/make.rs:

- Lane::Urgent represents a pipeline requested by a draw/dispatch; Lane::Background represents speculative queued work.
- PermitLimits reserves capacity for urgent work and limits inline title-thread compiles separately.
- PermitState tracks total, background and inline permits, worker ownership and live workers.
- Background admission is reduced by WriterPace and CommitPressure; urgent work is not paced.
- Queue::pop can return Claimed::NoPermit while leaving the item queued. It does not pop a task and then block a worker waiting for capacity.
- CompilePermit is RAII: Queue::done returns the permit and the queue's availability condition wakes workers.

This is the strongest in-repo precedent for a future shared admission design. Do not copy the full pipeline PermitState wholesale: its worker slots, shader-stage ownership, writer pacing and inline title-thread rules are pipeline-specific. Extract only the generic concepts (work class, reserved capacity, non-blocking admission, RAII release and pressure-aware limits).

The major cross-pool problem is wake-up coordination. The pipeline design can check queue state and permit state under one queue mutex/condition variable. WorkQueue, deferred-list translation, DirectStorage, shadow and subrender have independent queues and wake mechanisms. The preferred candidate for these mutex/condition-variable pools is a registry of weak per-pool wake handles that reuse each pool's existing work condition variables. A single central scheduler remains the more invasive alternative. This wake protocol is a first-class architecture decision, not an implementation detail.

### Existing per-pool wake mechanisms

| Pool | Work-availability wake primitive | Integration note |
|---|---|---|
| Pipeline | One queue condition variable paired with the permit/queue mutex. | Queue and permit state can be checked together; this is why its NoPermit path can leave work queued without a lost wake. |
| WorkQueue | Each pool has separate lead and helper condition variables in Seats. | A budget release may need to wake both classes, not just one worker. |
| Deferred-list translation | Global READY queue mutex plus WORK condition variable. | The worker queue is shared by the translator threads. |
| DirectStorage | Separate work and finished condition variables. | Work wakes should be integrated; finished is completion signaling and should not be broadcast for admission. |
| Shadow wide pool | WidePool.more condition variable; separate done condition variables signal completion. | Admission should wake work waiters, not completion waiters. |
| Title subrender | READY condition variable in subrender/schedule.rs. | Its scheduler has its own queue and priority semantics. |
### Candidate wake fanout

A shared budget can preserve each pool's local condition variable and add a registry of weak wake handles:

1. A worker holds its local queue mutex while checking for work and calling budget.try_acquire (the only nested lock order is queue, then budget). If no permit is available, the task remains queued and the worker enters its local Condvar::wait, which atomically releases the queue mutex.
2. Permit release updates budget state under the budget mutex, then drops that mutex before waking any pool.
3. The manager upgrades weak wake handles for pools/classes that can use the newly available capacity. Each handle locks its queue mutex and notifies only work-availability condition variables.
4. Because the wake handle takes the same queue mutex that the worker holds until Condvar::wait releases it, the notification cannot be lost between the worker's predicate check and wait.
5. Never hold the budget mutex while taking a queue mutex. WorkQueue wake handles notify both lead and helper condition variables; DirectStorage wakes work but not finished; shadow wakes more but not done; completion condition variables are excluded.
6. If a future queue cannot provide a mutex-protected wait, add a generation/epoch to that queue's wake handle as a fallback. Avoid broadcasting a global condition variable to every worker.

This design reuses existing queue waits and avoids busy polling. Tests must force permit release between predicate check and wait, and cover pool shutdown, worker cancellation, class fairness, all permits occupied, and progress without lock inversion. It is a design candidate, not an implementation commitment.
## Candidate admission designs

These are alternatives for a later implementation, not changes made here.

### A. Shared static quota allocator

A process-wide allocator assigns worker quotas by class when pools initialize. It is the least invasive option, but lazy pool creation and later workload changes make allocation order-sensitive. It also requires pools to support lowering their active limit after startup.

### B. Runtime cooperative permits

Pools request a permit only around CPU-bound work. The budget tracks active work by class, with reserved capacity for frame-critical work and lower priority for background compilation. A denied task must remain queued or be requeued; a worker must not block while holding the task. This is more adaptive, but requires careful fairness, cancellation and nested-work rules.

### C. Central priority scheduler

A single scheduler owns queues for frame-critical, interactive, streaming and background work and dispatches onto a shared worker set. This offers the strongest control and work stealing, but it is a major migration: existing pools have different task lifetimes, wake-up rules, affinity and blocking behavior.

### Concrete candidate API (not implemented)

If the measurements justify a shared budget, a concrete first design is:

- Leaf crate larp-core: AdmissionClass (Urgent, Interactive, Background), CpuBudgetConfig, CpuBudget, PermitGuard and an AdmissionWake trait. Keep this layer free of Windows topology discovery.
- App/placement layer: build CpuBudgetConfig from the active LARP_CORES mode, effective process CPU sets, fast-core count and L3 domains. Own quota policy and update it when placement changes.
- Worker pools: register Weak<dyn AdmissionWake> handles by class. A handle locks that pool's queue state and notifies only its work-availability condition variables.
- Admission: while holding the local queue mutex, a worker checks for queued work and calls CpuBudget::try_acquire(class). On None, it leaves the task queued and waits on the local condition variable. It must not pop a task and then block for a permit.
- Execution: PermitGuard covers only the CPU-bound phase. Drop it after releasing the local queue mutex; guard release updates budget state, drops the budget lock, then fans out wake notifications.
- Initial scope: deferrable background pools only (pipeline background work, DirectStorage and generic prefetch/eviction queues). Keep list translation, title subrender, audio/input and driver-owned threads outside the first cap.
- Migration: leave the current pipeline permit queue intact initially. Once the shared primitive is proven, pipeline background admission can delegate to it while preserving its urgent reserve, inline title-thread rules and writer/commit-pressure controls.

Critical lock rule: queue -> budget is the only nested acquisition order. Permit release must never hold the budget mutex while acquiring a queue mutex, and PermitGuard must not be dropped while its pool queue mutex is held. This prevents the release wake fanout from deadlocking against a worker checking admission.
**Current recommendation:** keep this PR telemetry-only. If evidence supports admission, the strongest next step is a topology-aware hierarchical cooperative budget modeled on the pipeline queue's lane/permit semantics, with the generic permit primitive in larp-core and topology/quota policy initialized by app/placement. Extend it first to deferrable background pools only. Cross-queue wake-up fanout is the highest-risk design point and must be solved before implementation. Keep frame-critical list translation, title recording, audio/input and driver-owned work outside the first cap.

## Measurement plan

Use the benchmark resource profiles being developed under [issue #1282](https://github.com/larpcitybackup/larp/issues/1282) and [PR #1303](https://github.com/larpcitybackup/larp/pull/1303) rather than inventing a second benchmark configuration format.

1. Capture repeatable gameplay, loading and streaming scenes where list translation, PSO compilation, DirectStorage, mip/texture work and shadow work overlap.
2. Record the per-pool snapshots from this change and the existing pipeline, DirectStorage and shadow diagnostics.
3. Capture Windows ETW/WPA or equivalent OS data: runnable threads, context switches, per-thread CPU time, priority and CPU-set placement. Thread count alone is insufficient.
4. Sweep the benchmark's CPU worker cap and RAM/VRAM constraints across representative low-, mid- and high-core devices. Keep scene, resolution, quality and capture duration fixed.
5. Compare:
   - p50/p95/p99 frame time and frame-time variance;
   - CPU submit/recording time and queue latency;
   - per-pool queue depth, awake/busy workers and task throughput;
   - GPU idle gaps while CPU queues are non-empty;
   - runnable threads and context switches per logical/physical core;
   - RAM and VRAM pressure, especially where pipeline and DirectStorage workers overlap.

Run multiple captures per configuration. Do not infer a gain from a single frame, a worker-count reduction, or a synthetic queue-only test.

## Admission decision gates

A later admission implementation should not begin until all of the following are true:

- captures show simultaneous runnable CPU work from multiple pools exceeding the effective capacity of the process's allowed CPU sets;
- the contention is correlated with frame-critical queue delay, CPU submit time or GPU idle gaps;
- a proposed policy can defer background work without holding a permit across waits or blocking worker threads with popped tasks;
- A/B captures show better frame-time tails or GPU utilization without reducing useful background throughput or causing starvation;
- tests cover cancellation, pool shutdown, nested work, queue saturation and progress when the budget is fully occupied.

If those conditions are not met, keep the existing local pool policies. More global scheduling is not automatically faster.

## Related work

- Architecture audit and findings: [issue #1302](https://github.com/larpcitybackup/larp/issues/1302).
- Benchmark constraints and resource profiles: [issue #1282](https://github.com/larpcitybackup/larp/issues/1282), [PR #1303](https://github.com/larpcitybackup/larp/pull/1303).
- Pipeline permit diagnostics: [PR #420](https://github.com/larpcitybackup/larp/pull/420).
- Existing performance candidate tracker: [issue #958](https://github.com/larpcitybackup/larp/issues/958).
