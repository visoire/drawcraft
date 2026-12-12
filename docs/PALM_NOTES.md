# Palm rejection: comparison note

Date: 2026-12-12. A reading comparison of `crates/tablet/src/palm.rs` with the pointer handling of
one MIT-licensed note app. No code was copied, no behavior was changed, and nothing was tried on
real hardware.

| Question | DrawCraft | The other app |
|---|---|---|
| How long are new touches ignored after the pen | 350 ms after the pen last touched, moved or hovered, and always while it is down | 1.5 s counted from the last pen *down* |
| A stroke longer than that window | Still rejected: the pen is tracked as down | A palm landing later is accepted and interrupts the stroke (from reading the code) |
| Hover before the tip lands | Rejects touches | Not used |
| Palm already resting when the pen lands | Dropped, and the finger stroke it started is cancelled | Not handled; only new touches are filtered |
| Two or more fingers | Pan and pinch; quick two or three finger taps undo and redo | Drawing stops until all fingers lift |
| One finger with the eraser or lasso | Not checked here | Waits for move or lift, so a brushing palm erases nothing |

## To test on a tablet before changing anything

1. Is 350 ms long enough between words, when the hand lifts and lands again? A longer window
   also delays deliberate finger panning after writing.
2. In "pencil and finger" mode with the eraser: does a palm that lands shortly before the pen
   erase anything? If so, hold back single-finger erasing until the finger moves or lifts.