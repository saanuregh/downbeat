//! "The same work is done once": joining queued work, a scheduled occurrence taking over another
//! one's queued run, waking a run that waits for the next scheduled time, and taking turns.

mod held_turns;
mod joining;
mod taking_over;
mod turns;
mod waking;
