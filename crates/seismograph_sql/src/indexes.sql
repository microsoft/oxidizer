CREATE INDEX allocations_thread_id ON allocations(thread_id);
CREATE INDEX runtime_thread_id ON runtime(thread_id);
CREATE INDEX io_thread_id ON io(thread_id);
CREATE INDEX cache_thread_id ON cache(thread_id);
CREATE INDEX general_thread_id ON general(thread_id);
CREATE INDEX runtime_worker_id ON runtime(worker_id);
