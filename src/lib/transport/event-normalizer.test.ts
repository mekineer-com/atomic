import { describe, expect, it } from 'vitest';
import { normalizeServerEvent } from './event-normalizer';

describe('normalizeServerEvent', () => {
  it('preserves database/conversation scope on durable chat changes', () => {
    const event = { type: 'ChatStateChanged', database_id: 'test-db', conversation_id: 'test-chat' };
    expect(normalizeServerEvent(event)).toEqual({ event: 'chat-state-changed', payload: event });
  });
  it('normalizes memU review changes', () => {
    const category = { id: 'category:c1', summary: 'Notes', approved_summary: 'Notes', members: [] };
    expect(normalizeServerEvent({
      type: 'MemuReviewsChanged',
      category_id: 'category:c1',
      summaries_revision: 9,
      pending: false,
      category,
      user_id: 'owner',
      soul_id: 'soul',
    })).toEqual({
      event: 'memu-reviews-changed',
      payload: { category_id: 'category:c1', summaries_revision: 9, pending: false, category },
    });
  });

  it('preserves the canonical memory ID on membership changes', () => {
    const category = { id: 'category:c1', members: [{ id: 'memory:m1' }] };
    const change = { category_id: category.id, summaries_revision: 10, pending: false, category, memory_id: 'memory:m1' };
    expect(normalizeServerEvent({ type: 'MemuReviewsChanged', ...change })).toStrictEqual({
      event: 'memu-reviews-changed', payload: change,
    });
  });

  it('normalizes soul-summary changes', () => {
    const summary = { kind: 'narrative_self', summaries_revision: 10 };
    expect(normalizeServerEvent({ type: 'MemuSoulSummaryChanged', summary })).toEqual({
      event: 'memu-soul-summary-changed',
      payload: summary,
    });
  });

  it('delivers the created entity to open pickers', () => {
    const entity = { id: 'e1', atom_id: 'entity:e1', name: 'Drift' };
    expect(normalizeServerEvent({ type: 'MemuEntityCreated', entity })).toEqual({
      event: 'memu-entity-created', payload: entity,
    });
  });

  it.each([
    { approved_at: '2026-07-05T00:00:00Z' },
    { approved_at: null, previous_summary: 'Before' },
  ])('preserves memory review metadata: %j', (review) => {
    const atom = { id: 'memory:m1', content: 'After', memory_ref: 42, ...review };
    expect(normalizeServerEvent({ type: 'MemuMemoryEdited', atom })).toStrictEqual({
      event: 'atom-updated', payload: atom,
    });
  });

  it.each([false, true])('normalizes scoped memory deletion (by agent: %s)', (by_agent) => {
    expect(normalizeServerEvent({
      type: 'MemuMemoryDeleted', id: 'memory:m1', user_id: 'owner', soul_id: 'soul', by_agent,
    })).toEqual({ event: 'memu-memory-deleted', payload: { id: 'memory:m1', by_agent } });
  });
});
