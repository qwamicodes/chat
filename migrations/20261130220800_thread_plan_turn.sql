-- thread_plan_turn: where the thread's plan was last made or updated, as the
-- index of the first block of that turn, so the plan can show what the agent
-- said about it. NULL when unknown.

ALTER TABLE threads ADD COLUMN plan_turn INTEGER;
