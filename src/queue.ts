/**
 * In-memory job queue with a concurrency limit. Jobs with the same key never run at the
 * same time, and a newly queued job replaces a still-pending job with the same key (so a
 * burst of pushes to one PR results in one review of the latest commit, not one per push).
 */
export class KeyedQueue<T extends { key: string }> {
  readonly #concurrency: number;
  readonly #worker: (job: T) => Promise<void>;
  readonly #onReplaced: ((replaced: T, by: T) => void) | undefined;
  readonly #pending: T[] = [];
  readonly #running = new Set<string>();
  #idleWaiters: (() => void)[] = [];

  constructor(concurrency: number, worker: (job: T) => Promise<void>, onReplaced?: (replaced: T, by: T) => void) {
    this.#concurrency = concurrency;
    this.#worker = worker;
    this.#onReplaced = onReplaced;
  }

  enqueue(job: T): void {
    const existing = this.#pending.findIndex((pending) => pending.key === job.key);
    if (existing >= 0) {
      const [replaced] = this.#pending.splice(existing, 1, job);
      if (replaced) this.#onReplaced?.(replaced, job);
    } else {
      this.#pending.push(job);
    }
    this.#pump();
  }

  get size(): { pending: number; running: number } {
    return { pending: this.#pending.length, running: this.#running.size };
  }

  /** Resolves once nothing is pending or running. */
  idle(): Promise<void> {
    if (this.#pending.length === 0 && this.#running.size === 0) return Promise.resolve();
    return new Promise((resolve) => this.#idleWaiters.push(resolve));
  }

  #pump(): void {
    while (this.#running.size < this.#concurrency) {
      const index = this.#pending.findIndex((job) => !this.#running.has(job.key));
      if (index < 0) break;
      const [job] = this.#pending.splice(index, 1);
      if (!job) break;
      this.#running.add(job.key);
      this.#worker(job)
        .catch(() => {}) // the worker records its own failures
        .finally(() => {
          this.#running.delete(job.key);
          this.#pump();
        });
    }
    if (this.#pending.length === 0 && this.#running.size === 0) {
      const waiters = this.#idleWaiters;
      this.#idleWaiters = [];
      for (const resolve of waiters) resolve();
    }
  }
}
