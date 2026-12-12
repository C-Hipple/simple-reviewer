import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { KeyedQueue } from '../src/queue.ts';

interface Job {
  key: string;
  name: string;
}

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((r) => (resolve = r));
  return { promise, resolve };
}

describe('KeyedQueue', () => {
  it('runs at most `concurrency` jobs and never two with the same key at once', async () => {
    const started: string[] = [];
    const gates = new Map<string, ReturnType<typeof deferred>>();
    const queue = new KeyedQueue<Job>(2, async (job) => {
      started.push(job.name);
      const gate = deferred();
      gates.set(job.name, gate);
      await gate.promise;
    });

    queue.enqueue({ key: 'a', name: 'a1' });
    queue.enqueue({ key: 'a', name: 'a2' });
    queue.enqueue({ key: 'b', name: 'b1' });
    queue.enqueue({ key: 'c', name: 'c1' });
    assert.deepEqual(started, ['a1', 'b1'], 'a2 waits for a1 even though a slot is free');

    gates.get('a1')!.resolve();
    await new Promise((r) => setImmediate(r));
    assert.deepEqual(started, ['a1', 'b1', 'a2']);

    gates.get('b1')!.resolve();
    gates.get('a2')!.resolve();
    await new Promise((r) => setImmediate(r));
    gates.get('c1')!.resolve();
    await queue.idle();
    assert.deepEqual(started, ['a1', 'b1', 'a2', 'c1']);
  });

  it('replaces a pending job with the same key', async () => {
    const ran: string[] = [];
    const replaced: string[] = [];
    const gate = deferred();
    const queue = new KeyedQueue<Job>(
      1,
      async (job) => {
        ran.push(job.name);
        if (job.name === 'first') await gate.promise;
      },
      (old, by) => replaced.push(`${old.name}->${by.name}`),
    );
    queue.enqueue({ key: 'pr', name: 'first' });
    queue.enqueue({ key: 'pr', name: 'second' });
    queue.enqueue({ key: 'pr', name: 'third' });
    gate.resolve();
    await queue.idle();
    assert.deepEqual(ran, ['first', 'third']);
    assert.deepEqual(replaced, ['second->third']);
  });

  it('keeps going after a job throws', async () => {
    const ran: string[] = [];
    const queue = new KeyedQueue<Job>(1, async (job) => {
      ran.push(job.name);
      if (job.name === 'boom') throw new Error('boom');
    });
    queue.enqueue({ key: 'a', name: 'boom' });
    queue.enqueue({ key: 'b', name: 'after' });
    await queue.idle();
    assert.deepEqual(ran, ['boom', 'after']);
  });
});
