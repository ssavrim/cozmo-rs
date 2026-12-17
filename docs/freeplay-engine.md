# Pure freeplay event engine

`cozmo::freeplay_engine` is the parity port of PyCozmo's
`pycozmo.freeplay_engine`, the reusable deterministic scheduling mechanism
behind flagship freeplay. Both implementations are pinned by the shared
vectors in `tests/fixtures/freeplay_engine_vectors.json` (byte-for-byte the
same file as `pycozmo/tests/freeplay_engine_vectors.json` in PyCozmo).
Discrete outputs match exactly, scores within 1e-9, and consuming one draw
more or fewer than a vector specifies is a failure. A behavior that exists
in only one implementation is a bug in the boundary.

## Boundary

- The engine is pure: monotonic time (seconds) and uniform draws in `[0, 1)`
  are explicit inputs. It reads no clock, RNG, file, environment or socket,
  owns no transport or thread, and never issues a robot command.
- State is an explicit `FreeplayEngine` object owned by the caller, one per
  session. `reset(now)` starts fresh with no carry-over; `cancel(now, reason)`
  empties the queue. Nothing persists.
- The caller owns observations, product policy (which kinds exist, ranks,
  cooldown durations, feature enablement), admission through its safety gate,
  playback, motion protection and Stop/Resume. Safety authority never moves
  into the engine: `reserve` only proposes, `admit` records that the caller's
  gate already accepted.
- There is no Brain equivalent in this module and it must not grow one.
- No original application assets or extracted configuration ship here. Every
  shipped default (ranks are caller-supplied; thresholds, family scores,
  routes and durations in `FreeplayConfig`) is synthetic and overridable.

## Queue: nothing is discarded silently

Events move through `received`, `pending`, `reserved`, `admitted`, then a
terminal state. Every removal returns a `Transition` for the caller to
journal: `done`, `interrupted` (with reason), `expired`, `merged`
(`merged_into_<id>`, by merge key against queued/active work or a recent
admission inside the merge window), and `refused` (`probability`,
`queue_full`, `displaced_by_higher_rank`, `cooldown`, `wheels_disabled`,
`reservation_timeout`, `interaction`, or the caller's cancel reason).

- Priority is rank, then arrival order. An event interrupts the active one
  only at rank `interrupt_rank` (65) or above and strictly above the active
  rank. Busy, retry-delayed and not-ready events stay pending; they are
  never refused for being early.
- Pending events expire after their TTL (urgent 4 s, normal 35 s by default,
  or a caller TTL). Expiry while a higher-ranked event is active reports
  `lower_rank_while_busy`.
- The queue is bounded (`queue_capacity`, 64). A higher-ranked arrival
  displaces the lowest-ranked pending event with a transition; otherwise the
  arrival itself is refused `queue_full`.
- A reservation is bounded by `reserve_timeout_seconds`; a caller that never
  admits or requeues gets a `reservation_timeout` refusal, not a silent loss.
  `requeue` returns a reserved event to pending with a playback retry delay,
  or terminates it explicitly on expiry or a full queue.
- Cooldowns live in one ledger (`cooldowns`) and commit only at admission;
  reservation, probability refusal, expiry, merge and requeue write nothing.
  Family rest periods commit to the same ledger (`family:<id>`) when a
  family ends.

## Watchdog: bounded active, never truncated

`admit(now, id, ends_at)` takes the caller's estimated playback end. The
media deadline is `max(now, ends_at, now + hold) + media_grace_seconds`
(3 s), so a long clip is never cut at a fixed age: while media is busy the
active end extends only up to that deadline, and at the deadline the event
is released as `interrupted` / `watchdog/media_busy_timeout` and scheduling
unblocks. Playback itself and motion protection stay with the caller's
controllers. A newly admitted clip starts its own watchdog episode even if
the previous one timed out while media stayed busy.

With no active event, `idle_media_timeout_seconds` (20 s) of continuous
media-busy unblocks scheduling once per busy episode, reported as a
`watchdog` timeout transition; the episode resets when media goes idle.
`advance`/`reserve`/`background` report `media_blocks` so the caller can
gate playback without reimplementing the watchdog.

An open-ended admission (`ends_at=None`, for example a feeding window) has
no media deadline but is still bounded by `max_active_seconds`, released as
`interrupted` / `active_timeout`.

## Anti-silence, boredom, activity scoring

`background(now, observation, draws)` runs only when nothing is active,
reserved or pending:

- Boredom progression: a `bored` fallback admitted after
  `bored_alone_seconds` (30 s) without interaction starts stage 1; at 60 s a
  `boredom_activity` (exploration, or cube play with a cube) is scheduled if
  eligible; at 120 s a `boredom_protest`. `interacted(now)` resets the stage
  and refuses pending bored work with a transition.
- Anti-silence: after `silence_face_seconds` (20 s) with a face or
  `silence_alone_seconds` (30 s) alone since the last expression, a
  `fallback` (`social_glance` / `bored`) is scheduled. A refused fallback
  waits `fallback_retry_seconds` before another is offered.
- Otherwise, at a freeplay opportunity, one interval draw sets the next
  opportunity, then eligible families are scored: flat score, mood factor,
  repetition penalty graph over the time since the last stop (suppressed
  for 1 s after a clean stop), running penalty graph plus a chooser
  bonus graph for the current family, and one
  noise draw per eligible non-running family in configuration order.
  Configuration order breaks ties. The current family is kept until its
  minimum duration, and ended at its maximum (capped at 60 s), when it
  becomes ineligible, or when a critical need strictly prioritizes `calm`.
- Needs enter as bracket observations (`Full`/`Normal`/`Warning`/`Critical`
  per need, from the caller's needs model): any critical need strictly
  prioritizes the calm family, and low energy excludes the wheel families
  (`exploration`, `cube_play`) from scoring. Mood enters as happy/confident
  values classified by `simple_mood` (Happy above 0.33, Sad below happy
  −0.33 or confident −0.29, Sad first), with synthetic score factors
  (sad: calm ×1.25, social ×0.75; happy: social/games ×1.1).

## Behavior scoring formulas

`ScoreGraph` is a piecewise-linear graph over time (clamped at the ends),
`BehaviorCandidate` one behavior as the choosers see it, and
`evaluate_behavior_score` / `choose_scored_behavior` /
`choose_priority_behavior` implement the clean-room formulas exactly:

- Base score is the mood-scorer score when mood scorers exist
  (`mood_score` set), else the configured constant; the running score
  defaults to the base score.
- Running raw score: `(running score + accumulated bonus)` times the
  running penalty graph over the running duration when enabled (1.0 if
  never started). The accumulated bonus is fed by the caller while acting
  (`FreeplayEngine::increase_score_while_acting` for families, where it
  influences the next family choice and resets when a new action is
  admitted or the family ends).
- Not running: 0 when not runnable (base condition, own condition, or a
  behavior cooldown not yet elapsed), else base score times the repetition
  penalty graph over the time since the last stop when enabled, suppressed
  during the first second after a clean stop (`stopped_cleanly`; for
  families, reaching the maximum duration or an explicit `change_family`).
- Scored chooser iterates candidates by ascending id (the ordered map).
  A raw score `<= 0` is ignored and consumes no draw. The running
  candidate scores `max(raw + bonus_graph(duration) + 0.1, 0.01)` and
  consumes no draw; every other passing candidate adds one uniform draw
  times 0.1, consumed in id order. Strict argmax: first wins ties, no
  winner when nothing passes, and more than one running candidate passing
  is reported (`multiple_running`) instead of hidden.
- Strict-priority chooser returns the first candidate in list order that
  is running or runnable; list order is the priority.
- `ActivityGate` is the activity strategy: the cooldown is
  `base + draw * span`, re-drawn at expiry inside `wants_to_start` (one
  draw, committing the next cooldown whether or not the caller starts),
  gated by a minimum mood threshold, with can-finish / must-finish run
  durations and an optional start-in-cooldown.

The 0.1 noise span, 0.1 running constant, 0.01 running floor and 1 s
suppression window are proven formula constants. Graph points, base and
mood scores, penalty enablement, priority lists, cooldown base/span and
mood thresholds are unknown original configuration: they are injected
parameters with synthetic defaults where the family scheduler needs them,
never presented as original values. Family scoring (`score_activities`)
runs these same formulas, with configuration order as the ascending
candidate order: injected `repetition_graph` /
`running_penalty_graph` / `chooser_bonus_graph` when set, otherwise
synthetic two-point graphs derived from the scalar config fields.

Draw order is part of the contract: a probability below 1 consumes exactly
one draw at `receive`; a freeplay opportunity consumes the interval draw
first, then scoring draws. Missing or out-of-range draws and non-monotonic
time return an error; the required draw count is validated before family
or schedule state changes, and any transitions already produced by that
call (for example expiries) are retained for `drain_transitions()` so the
caller can still journal them.
