# Asynchronous submission

Status: built (`crates/larp-gpu/src/submitter.rs`), on by default;
`LARP_SUBMIT_THREAD=0` turns it off.

## The problem

In late mode (`crate::host::late`, the default) the title's
`ExecuteCommandLists` already does not wait for the card. But it still does
all of the layer's preparation of the submission on the title's own thread,
inside the call (`Host::execute_late` → `Host::submit`):

- the write-watch asking for the copies the lists read (`watch::ask_once`);
- each list's deferred steps (`run_deferred`: fills of constants from title
  memory, refreshes of host copies, exact refreshes, host reads);
- the preludes, the batch flush, snapshots of what shaders may write;
- uploads of pieces, texture events' copies, buffer objects' bytes, the
  fed heap's copies;
- the card copy plan (`plan_card_order`) and the host's
  `ExecuteCommandLists` and signals.

The frame line's "ms preparing" is this time: 5-15 ms a frame in the city
(log of 2026-12-06), growing with draws. The thread that pays it is the
title's submitting thread, which its render thread waits for: the time is on
the frame's critical path. On the 7800X3D (8 cores, 16 threads) the title's
threads do not fill every logical processor all frame, so the same work on
another thread would mostly overlap with the title's next work.

## The idea

The title's call does only what must happen in it, and hands the rest to one
submission thread per process, in the order the calls came:

1. **In the title's call** (unchanged): take the lists' host sides off the
   title's lists (`list::detach`, which already exists because the title may
   reset its lists while a submission is held or in flight), note the
   upscaler dispatch for frame generation (`dlssfg::submitted`), split lists
   that wait for memory values (`detach_parts`). Then push
   `Submit { lists, order, queue, after }` onto the submission queue and
   return.
2. **On the submission thread**: pop items in order and run exactly what
   `execute_late` runs today: `Host::submit`, then the push of the flight
   onto the line, the in-air ranges, the relay's wake-up.

The work and the code that does it stay the same; only the thread changes.

### Why this is mostly a change of thread, not of logic

- `execute_late` already runs off the title's threads: a queue held at a
  fence or memory value is released by `queue::release_held`, which the
  fence code, the helper thread, the memory-value watcher and the present
  call, and each release runs the held submission through the same path.
  So `Host::submit` does not rely on running on the thread that recorded.
- Detached host lists are already independent of the title's list objects.
- Bytes the preparation reads from title memory (constants, upload memory)
  are what the console's GPU would read when the lists execute, which is
  after the call returns anyway. The title cannot reuse that memory until
  the GPU is done, which it learns from fences the layer signals only after
  the submission really ran. Reading them a little later reads the same
  bytes.
- The write-watch asking later only finds more pages written (CPU writes
  made after the call): more refreshing, never less.

## What must be ordered (the hard part)

Everything the title does to a queue after `ExecuteCommandLists`, and
everything that looks at the line of flights, must see the queued
submissions as if they had been sent:

| Event | Today | With the submission thread |
|---|---|---|
| Queue `Signal` | `late_signal` pushes `Late::Signal` onto the line | Pushed onto the submission queue behind the submissions, so the fence is set after them |
| Queue `Wait` | Holds what the queue gets next (`Held`) | Same, but "what the queue gets next" includes items still on the submission queue for it: the wait goes onto the submission queue too |
| A held queue released (`release_held`) | Calls `execute_late` on the releasing thread | Pushes onto the submission queue (keeps order with the title's own calls) |
| Present | Runs held work, then presents | Drains the submission queue first (a sync point every frame) |
| A settle (CPU reads memory flights write: `settle`, `relay_wait`, `late_blocked`) | Looks at the line | Drains the submission queue first, then looks: a queued submission can write that memory too |
| Title waits on a fence on the CPU | Fence value from the card | Unchanged: the value only moves when the submission ran; the thread always makes progress, so no deadlock |
| Frame generation's own lists (`run_own`) | Sent at present | After the drain at present, as now |

Draining at present bounds the queue to one frame of submissions, keeps
frame pacing as it is, and means the change can only move work within a
frame, not add latency across frames.

## What it should gain

Up to the "ms preparing" figure, off the title's submitting thread, per
frame: 5-15 ms in the city, minus whatever the title's thread then waits at
the drain (the present) because the submission thread is not done. The total
CPU work does not change; one more thread does it.

How to measure before and after:

- `LARP_CARD_TIMES=1`: the frame-wait report gives the time inside the
  title's `ExecuteCommandLists` per frame (`framewaits::Call::Execute`), the
  number this change cuts.
- The frame line's "ms preparing" stays (it is the same work); the
  "times between presents" median and 99th percentile are the result.
- The thread is on by default; `LARP_SUBMIT_THREAD=0` keeps the old path
  (submissions sent inside the title's call) for A/B runs.

## Risks

- **Ordering bugs** show up as wrong fences: a hang (a wait never met) or
  reading memory before it is written. Every queue event goes through the
  one submission queue, and every reader of the line drains it first: that
  rule is what has to hold, and it is reviewable in one place.
- **Thread-local state** in the submit path (`PLANNED`, `CARD_COPIES` in
  `host.rs`, the submission zones) is per thread: it must be used only by
  the submission thread, which is true if every submission goes through it.
- **Diagnostics** that tie a submission to the title's thread (captures,
  `passes::submitted`) stay in the title's call.
- **Non-late mode** (`LARP_GPU_TIMING` set): unchanged; the thread is only
  for late mode.

## Plan

1. Measure: `LARP_CARD_TIMES=1` run for the baseline (the same run as the
   DXIL survey and the card-times tags).
2. Build behind `LARP_SUBMIT_THREAD` (off by default at first): the submission
   queue, the title's call pushing onto it, signals and waits and releases
   through it, drains at present and before every settle.
3. Default on (`LARP_SUBMIT_THREAD=0` turns it off), so every run measures
   it; the startup "defaults:" line says whether it ran.
