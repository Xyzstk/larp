# Resource profiles for benchmark receipts (offline)

The optional `resource_profile.py` tool validates a resource-profile request and,
when available, external reporter metadata. It produces a separate
`larp-resource-profile-receipt@1` JSON without launching any process or game,
applying an affinity, modifying an environment/settings file, assigning a Job
Object, creating a cgroup, or allocating memory to induce pressure. It has no
privileged operations or platform-specific dependencies. Keep private captures
outside the checkout. Python 3.10+ standard library.

This is the planning/metadata part of constrained benchmark support, not an
enforcement adapter. The current POSIX `tools/frame-report/route_bench.py`
substitutes scene arguments, sets the input-script environment and starts its
own process group; it does not apply or read back these quotas. The Windows
analyzer and existing samplers report measurements, not quotas. Existing
`LARP_PRELOAD_THREADS` and `LARP_SUBRENDER_WORKERS` are real worker-pool settings,
not limits on the entire process's CPU time. Use this companion alongside
the ordinary [measurement report](ANALYZE.md) and
[raw pacing comparison](../frame-report/PACING.md); the existing runner and
report formats stay unchanged. No benchmark or profiler results are generated
by this tool.

## Request

Record one JSON file per run, e.g. `run.profile-request.json`. All values here
are synthetic examples, not measured settings:

```json
{
  "schema": "larp-resource-profile-request@1",
  "run_id": "town-A1",
  "platform": "windows",
  "preset": "vram-4g",
  "overrides": {
    "preload_workers": 4,
    "subrender_workers": 5,
    "cpu_quota": {"rate_per_10000": 2500},
    "ram_limit_mib": 8192
  }
}
```

Presets: `unrestricted` requests no extra cap and refuses non-null overrides;
`explicit` starts with all fields disabled; `vram-4g` requests
`card_budget_mib=4096` and `stream_budget_mib=2000`. Every individual option can
be disabled with explicit JSON `null`, including either preset's VRAM settings.
A disabled cap is not a request to remove an existing host limit or set a
worker pool to zero. A Linux request instead uses `"platform": "linux"` and
CPU quota `{"quota_us": 200000, "period_us": 100000}` for two CPU-equivalents of
fair-scheduler time per period; neither value is silently converted to a
Windows percentage. Both platforms use positive integral MiB for RAM/VRAM
requests. Card and stream values are 1..1,048,576 MiB, matching the runtime
budget parser; RAM metadata is a distinct OS-scoped request. Compilation
workers are 1..32 and recording workers 5..8. The profile intentionally rejects
out-of-range compiler counts rather than relying on the runtime's clamp (which
would change the explicit requested count).

Create a plan-only receipt without applying anything:

```sh
python tools/measure/resource_profile.py --request measure-out/run.profile-request.json --out measure-out/run.profile-plan.json
```

## Resource matrix and scope

| Profile | Example request | Meaning when actually enforced (not established by this tool) |
|---|---|---|
| Unrestricted | All null | No extra restrictions requested; runtime defaults and any externally inherited constraints can remain. |
| Compiler/renderer workers | 1/2/4/8 compiler workers; 5–8 renderer workers | One named pool's requested count. Other pools and CPU activity remain unrestricted. Read back the actual count; invalid/ignored settings and compiler guard effects can change it. |
| CPU affinity | Not supported by this request version | Placement constrains eligible processors, not CPU-time service. Group-aware Windows CPU sets and Linux effective cpusets/parent masks need separate readback. |
| Windows CPU | 2500/10000 | Job hard CPU rate uses a portion of system cycles or the parent's allocated share when nested; not an absolute core count. |
| Linux CPU | quota=200000 µs, period=100000 µs | Fair-scheduler bandwidth for the cgroup/descendants. Effective parent limits, cpusets and scheduler classes also matter. |
| Windows RAM | 8192 MiB process memory limit | Job Object process-commit ceiling counts committed virtual memory per associated process; distinct from job-wide commit and process working set. |
| Linux RAM | 8192 MiB memory.max | Cgroup aggregate charge includes descendants, file cache and other charges. Reclaim/OOM behavior matters; it is not an exact RSS ceiling for one process. |
| VRAM layer/stream | 4096/2000 MiB | LARP card-layer ceiling informed by advisory DXGI budget and title stream-pool ceiling. Neither is a physical VRAM, OS process RAM or card-model quota. |

Primary platform references:
[Windows Job Object CPU rate](https://learn.microsoft.com/windows/win32/api/winnt/ns-winnt-jobobject_cpu_rate_control_information),
[Windows Job Object process-memory limit](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_extended_limit_information),
[Linux cgroup v2 controllers](https://docs.kernel.org/6.12/admin-guide/cgroup-v2.html).
Worker scope and launch variable names are documented in
[environment-variables.md](../../docs/environment-variables.md).
Do not conflate an affinity, a worker count, CPU bandwidth or a working-set
trim with a hard process quota.

## Optional reporter metadata

A future platform adapter may supply a separate `larp-resource-profile-reported@1`
file. This envelope does not itself attest process membership, raw counter
provenance, hardware identity or actual enforcement. The tool validates
identity, types, scope and matching values, and binds the exact file digests.
It never infers an effective limit by copying a request or a sampled peak.
Example for a reduced, three-field request; adapt to the actual request:

```json
{
  "schema": "larp-resource-profile-reported@1",
  "run_id": "town-A1",
  "platform": "windows",
  "request_sha256": "<64 lowercase hex characters>",
  "binary_sha256": "<64 lowercase hex characters>",
  "source_commit": "<full build commit SHA>",
  "hardware": {
    "logical_cpus": 16,
    "physical_ram_bytes": 51539607552,
    "gpu_local_total_bytes": 12884901888
  },
  "observations": {
    "process_working_set_peak_bytes": 6442450944,
    "process_private_commit_peak_bytes": 7516192768,
    "dxgi_local_usage_max_bytes": 3221225472,
    "dxgi_local_budget_min_bytes": 9663676416
  },
  "readbacks": {
    "cpu_quota": {
      "mechanism": "windows_job_cpu_hard_cap",
      "status": "unsupported",
      "value": null
    },
    "ram_limit_mib": {
      "mechanism": "windows_job_process_memory_limit",
      "status": "readback",
      "value": 8192
    },
    "card_budget_mib": {
      "mechanism": "--card-budget",
      "status": "readback",
      "value": 4096
    }
  }
}
```

These example values are illustrative placeholders, not actual enforced facts.
Use true captured bytes for hardware totals and observations, or `null` if
unknown. Optional observation keys are: DXGI local usage maximum and budget
minimum, shared usage maximum (bytes); Windows process working-set and
private-commit peak (bytes), job summed user/kernel CPU time (100ns units);
Linux process RSS peak and cgroup memory peak (bytes), cgroup CPU usage
(microseconds). The source must state its real sampling interval/window and
semantics in the companion measurement report; this envelope alone validates
neither. Other fields and mechanism mismatches are rejected. A readback's
status is `readback`, `unsupported`, `failed` or `not_observed`, with `null`
for unavailable values. On Linux CPU mechanism is `linux_cgroup_cpu_max`
and memory is `linux_cgroup_memory_max`. Worker mechanisms are the two
exact environment-variable names above; stream uses `--stream-budget`.

```sh
python tools/measure/resource_profile.py --request measure-out/run.profile-request.json --reported measure-out/run.profile-reported.json --out measure-out/run.profile-receipt.json
```

A new output file is required. Invalid input exits 2 without a receipt;
a valid but unresolved requested limit also exits 2 with a diagnostic
receipt. Exit 0 means the plan/metadata is structurally valid, not that any
constraint was applied. Status is `plan_only`, `unresolved` or
`reported_unverified`; all outputs retain `measurement_comparable=false`
and `enforcement_verified=false`. A `reported_match` is only a comparison
of input fields. Missing, unsupported, failed or mismatched readbacks remain
unresolved. Disabled limits with actual readbacks may reflect inherited quotas
or default pool sizes and do not prove an unrestricted system.

## Optional fixed-budget VRAM sidecar link

When the same Windows run also has an available fixed-budget VRAM evidence
sidecar, retain its original JSON and raw sources. The validator that generated
that sidecar owns all raw GPU/host/log/scored-window checks; this tool does not
re-run them or combine those observations with the reporter's metrics.
Use one run ID, actual executable digest and build commit across both receipts,
and preserve the same explicitly requested card/stream ceilings.

Add the sidecar link to the profile receipt during offline generation:

```sh
python tools/measure/resource_profile.py --request measure-out/run.profile-request.json --reported measure-out/run.profile-reported.json --vram-receipt measure-out/run.vram-evidence.json --out measure-out/run.profile-linked.json
```

The optional link requires schema `larp-vram-evidence@1`, available status,
Windows reported run (not plan-only), matching run/binary/build identity, valid
source/configuration digests and complete announced observation families.
Both explicit card/stream requests and reported effective layer/pool ceilings
must match the fixed VRAM sidecar, with matching readbacks. A conflicting
sidecar fails without writing a linked receipt. The link stores the SHA-256
of the exact supplied sidecar bytes and `linked_identity_only`; it cannot
attest caller-supplied identity or independently verify those raw captures.
No measurements are copied between reports.

Missing or mismatched non-GPU requested limits remain unresolved and retain
exit 2 even when the VRAM identity link succeeds. A link never flips
`enforcement_verified`, `measurement_comparable` or
`hard_physical_vram_limit`. Omit the optional argument to preserve the
standalone profile format and behavior. Keep the existing capture and both
original sidecars for independent review.

## Remaining enforcement work and validation gate

Implement a separately reviewed, explicitly invoked platform adapter before
claiming a constrained benchmark. Windows needs a newly owned Job Object,
verified membership for the intended process/children, readback of limits and
parent/child inheritance, graceful allocation-failure/unsupported handling and
owned cleanup. Linux needs a delegated, uniquely owned cgroup, existing
controller support, parent limits/cpuset validation, verified process-tree
membership, readback and owned cleanup. A collector must not alter unrelated
processes, system-wide limits, user settings or pressure desktop GPU memory.
Neither mechanism is implemented or exercised here; this is the exact platform
gate. If any mechanism cannot be established, report unsupported, not a
successful constrained run. Do not equate different CPU/GPU architectures
solely because quota numbers match.

Validate only in an explicitly authorized isolated workload after implementing
that adapter. Bind actual build, workload, config, raw samples, route window,
hardware and enforcement receipts. Capture independent A/B arms at least three
times, alternate order, keep scope/limits and workload identical, and compare
variance, pacing, image quality, local/shared GPU, host/cgroup and paging
pressure. The [performance guidance](../../docs/agents/performance.md) remains
authoritative. The profile sidecar is not an automatic merge/release gate.

Smoke tests are offline, synthetic metadata only:
`python -m unittest discover -s tools/measure/tests -p test_resource_profile.py -v`.
No game, hardware, platform quota calls or timing assertion is needed.
