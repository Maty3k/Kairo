# ADR-0003: Five-minute clips, the recorder first, and an exit rule that asks

- **Status:** Accepted. Decision 42 in [PLAN §8](../PLAN.md#8-decision-log-and-open-questions) relaxed item 1 on 2026-12-26: the recorder may be built before the measurements
- **Date:** 2026-12-25
- **Decided by:** the owner (decisions 38 to 41 in [PLAN §8](../PLAN.md#8-decision-log-and-open-questions)); written up by Claude Code
- **Supersedes:** the length in item 5 of [ADR-0001](0001-architecture-and-stack.md), and the last step of its exit rule
- **Sources:** a review of the whole project on 2026-12-25; [PLAN §1.3, §2.2 and §4](../PLAN.md); [cookbook §5](../research/15-implementation-cookbook.md); [research 13](../research/13-amd-performance.md)

## Context

- Two months into M1, Kairo has good test instruments, and none of its own code captures a screen yet. The instruments still to come (`kairo-loadgen`, `pc bench`, `audio-soak`) measure a recorder that doesn't exist.
- The exit rule switches the engine from Rust to C# 14 calendar days after M3 starts unless M3's gate has passed or the owner replies "keep Rust". Work stops and starts with usage limits and with the PC's availability, so the calendar could decide it even if Rust works.
- Version 1 stopped at 120 s of replay. The owner wants at least 5 minutes, and AMD's own tool goes up to 20.
- The owner would also like people to be able to keep clips in their own cloud storage, if that is possible.

## Decision

1. **The recorder comes first.** `kairo-loadgen`, `pc bench` with its A/A noise floor, and `audio-soak` move from M1 to before M5's performance and sound gates (G3 and G5), and M1 closes on its gates 1 to 3. Two measurements stay before M3, because either could change the design: a quick frame-rate comparison in one of the owner's games (SP1) and the hotkey test (SP5). SP2's pacing traces stay too.
2. **The exit rule asks.** Counting stays as it is (decision 37). At 7 counted days, or 14 calendar days after M3 starts, without M3's timed gate, Claude stops engine work and asks the owner, with the evidence and a recommendation, whether to go on in Rust or switch to C#/.NET 10 NativeAOT. Nothing switches without an answer.
3. **Clips go up to 5 minutes in version 1, from memory.** The replay ring stays in RAM, sized by the longest binding. Longer clips still need v1.1's disk buffer. The second key stays at 2 minutes for a new user; the owner's is set to 5.
4. **Cloud storage is an idea in the backlog, not a commitment.** The simple form copies finished clips, after play, into a folder that the cloud provider's own app syncs. A sign-in inside Kairo would need its own ADR, `PRIVACY.md` and the owner's approval.

### Alternatives considered

| Option | Why not |
|---|---|
| Build the disk buffer now, for clips of any length | It writes to the SSD all the time while you play, and adds a second storage path to test before the first one works. Memory covers 5 minutes |
| 5 minutes as everyone's default for the second key | It would hold about 1 GB of memory whenever a game runs, whether or not the key is ever used |
| Drop the C# route | It is still the best way out if Rust and COM turn out to be the problem. Only the automatic switch goes |
| Finish M1's benchmark tools first, as planned | They answer nothing until there is a recorder to measure |

## Consequences

**Good**
- The first clip from Kairo's own code comes sooner, and the PC time that every gate needs goes to the recorder first.
- The owner decides about a change of language with evidence in hand, not a calendar.

**Costs**
- Memory: a 5-minute buffer holds about 950 MB at Recommended quality and up to 1.5 GB in heavy scenes (High and Smooth: about 1.4 GB, up to 1.9 GB). The app shows this next to each length, and on a PC short of memory Kairo keeps a shorter buffer and says so.
- Until M5 there is no statistical answer to "what does Kairo cost in FPS", only SP1's quick look: 3 pairs can show a large loss, not prove a small one.
- A 5-minute clip is too long for Discord's size limit at a good quality (about 480 kbps), so Kairo offers to trim first. Share links (M12) are planned for clips of up to 3 minutes; Q19 decides whether longer ones are trimmed or allowed.
- If the owner doesn't answer when the exit rule stops the work, the engine waits.

**To watch**
- A 5-minute save writes up to 1.5 GB: M3 checks that it passes `kairo-verify` and is saved in at most 5 s on an SSD [proposed].
- Pauses, lost sound and a game that closes must not spoil such a long buffer. The ring's rules in cookbook §5 cover them, and M5's G2 saves 5-minute clips.
