-- A thread's finish keeps its place ahead of the next turn across relays
-- (ADR-219, amended 2026-12-21).
--
-- A relay holds a finish in memory for the group window before writing it to
-- the outbox. If the daemon reconnects to another relay meanwhile and the next
-- turn starts there, that relay used to send the new turn's Android Live Update
-- first, and the late finish then replaced it. A relay that will write a finish
-- now marks it pending here at ingestion, in the same statement that records
-- the transition. Until that relay writes the finish (or gives it up) the
-- thread's later alerts wait, for at most a short hold, and the finish then
-- goes first. Old relays neither set nor read these columns.
ALTER TABLE push_thread_states
    ADD COLUMN finish_pending_at TIMESTAMPTZ,
    -- The relay process that holds the finish, so only its own later writes
    -- for the thread can clear the mark.
    ADD COLUMN finish_pending_by UUID;
