import { act, createElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const transport = vi.hoisted(() => ({
  invoke: vi.fn(),
  listeners: new Map<string, Set<(payload: unknown) => void>>(),
  subscribe: vi.fn((event: string, callback: (payload: unknown) => void) => {
    const listeners = transport.listeners.get(event) ?? new Set();
    listeners.add(callback);
    transport.listeners.set(event, listeners);
    return () => { listeners.delete(callback); };
  }),
}));
vi.mock('../../lib/transport', () => ({ getTransport: () => transport }));

import { EntityManager, EntityReader, MemoryEntityControls, entitySaveCommand } from './EntityManager';
import { normalizeServerEvent } from '../../lib/transport/event-normalizer';

const entity = (id: string, linked = false) => ({
  id, atom_id: `entity:${id}`, name: `Fictional ${id}`, normalized: id,
  entity_type: 'person', properties: { aliases: ['Original alias'], relationship: 'Original prose' },
  is_relationship: false, ignored: false, orphan: !linked, linked_memory_count: linked ? 1 : 0,
  last_mentioned_at: null, created_at: null, updated_at: null,
  memories: linked ? [{ id: 'memory:m1', memory_ref: '[M1]', memory_type: 'knowledge', summary: 'Fresh fictional link', happened_at: null, created_at: null }] : [],
});

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  transport.invoke.mockReset();
  transport.listeners.clear();
  vi.restoreAllMocks();
});

async function click(text: string) {
  await act(async () => {
    [...container.querySelectorAll('button')].find(button => button.textContent === text)!.click();
  });
}

function emitMemory(event = 'atom-updated') {
  // The serialized WebSocket Atom has no entity_ids/entity_names.
  transport.listeners.get(event)?.forEach(callback => callback({ id: 'memory:m1' }));
}

function emitMerge(keep_id: string, duplicate_id: string) {
  const event = normalizeServerEvent({ type: 'MemuEntityMerged', keep_id, duplicate_id,
    user_id: 'TestOwner', soul_id: 'TestSoul' })!;
  transport.listeners.get(event.event)?.forEach(callback => callback(event.payload));
}

describe('entitySaveCommand', () => {
  it.each([
    [false, false, 'update_memu_entity'],
    [false, true, 'promote_memu_relationship'],
    [true, false, 'update_memu_relationship'],
    [true, true, 'promote_memu_relationship'],
  ])('routes relationship=%s promoting=%s to %s', (isRelationship, promoting, command) => {
    expect(entitySaveCommand(isRelationship, promoting)).toBe(command);
  });
});

describe('entity reader ownership and link refresh', () => {
  it('coalesces hidden picker merges and does not load an inactive picker until opened', async () => {
    transport.invoke.mockResolvedValueOnce({ entities: [entity('B'), entity('C')] })
      .mockResolvedValue({ entities: [entity('A')] });
    const render = (active: boolean) => act(async () => {
      root.render(createElement(MemoryEntityControls, { memoryId: 'memory:atlas', active, onUpdated: vi.fn() }));
    });
    await render(false);
    expect(transport.invoke).not.toHaveBeenCalled();
    await render(true);
    expect(transport.invoke).toHaveBeenCalledExactlyOnceWith('list_memu_entities');
    await render(false);
    await act(async () => { emitMerge('A', 'B'); emitMerge('A', 'C'); });
    expect(transport.invoke).toHaveBeenCalledTimes(1);
    await render(true);
    expect(transport.invoke).toHaveBeenCalledTimes(2);
    await act(async () => {
      const input = container.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Fictional');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(container.textContent).toContain('Fictional A');
    expect(container.textContent).not.toMatch(/Fictional [BC]/);
  });

  it.each(['duplicate', 'unrelated draft'])('refreshes the roster after a merge with %s selected', async selected => {
    let merged = false;
    transport.invoke.mockImplementation(async (cmd: string, args?: { id: string }) => {
      if (cmd === 'list_memu_entities') return { entities: [
        entity('A', merged), ...(!merged ? [entity('B')] : []), entity('C'),
      ] };
      if (cmd === 'get_memu_entity') return entity(args!.id, merged && args!.id === 'A');
      throw new Error(cmd);
    });
    await act(async () => { root.render(createElement(EntityManager)); });
    const id = selected === 'duplicate' ? 'B' : 'C';
    await act(async () => {
      [...container.querySelectorAll<HTMLButtonElement>('aside button')].find(button => button.textContent?.startsWith(`Fictional ${id}`))!.click();
    });
    if (id === 'C') {
      await click('Edit');
      await act(async () => {
        const input = container.querySelector('article input')!;
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Unsaved unrelated name');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    }
    merged = true;
    await act(async () => emitMerge('A', 'B'));
    const list = container.querySelector('aside')!.textContent;
    expect(list).toContain('Fictional A');
    expect(list).toContain('1 memories');
    expect(list).not.toContain('Fictional B');
    if (id === 'C') {
      expect(container.querySelector<HTMLInputElement>('article input')?.value).toBe('Unsaved unrelated name');
      expect(transport.invoke.mock.calls.filter(([command, args]) => command === 'get_memu_entity' && args.id === 'C')).toHaveLength(1);
    } else {
      expect(container.querySelector('article h1')?.textContent).toBe('Fictional A');
      expect(container.textContent).toContain('Fresh fictional link');
    }
  });

  it.each(['active', 'hidden'])('retires the stale %s keeper draft and saves only refreshed merge fields', async visibility => {
    const merged = { ...entity('A', true), is_relationship: true,
      properties: { aliases: ['Original alias', 'Merged alias'], relationship: 'Merged relationship' } };
    let finish!: (value: typeof merged) => void;
    transport.invoke.mockResolvedValueOnce(entity('A'))
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce({}).mockResolvedValueOnce(merged);
    const render = (active: boolean) => act(async () => { root.render(createElement(EntityReader, { entityId: 'A', active })); });
    await render(true);
    await click('Make relationship');
    await act(async () => {
      const aliases = container.querySelector<HTMLInputElement>('input[placeholder="Comma separated"]')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(aliases, 'Stale draft alias');
      aliases.dispatchEvent(new Event('input', { bubbles: true }));
      const prose = container.querySelector('textarea')!;
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(prose, 'Stale draft relationship');
      prose.dispatchEvent(new Event('input', { bubbles: true }));
    });
    if (visibility === 'hidden') await render(false);
    await act(async () => emitMerge('A', 'B'));
    if (visibility === 'hidden') {
      expect(transport.invoke).toHaveBeenCalledTimes(1);
      await render(true);
    }
    expect(transport.invoke).toHaveBeenCalledTimes(2);
    expect(container.querySelector('article')).toBeNull();
    await act(async () => { finish(merged); });
    expect(container.textContent).toContain('Fresh fictional link');
    expect(container.querySelector('textarea')).toBeNull();
    await click('Edit');
    expect(container.querySelector<HTMLInputElement>('input[placeholder="Comma separated"]')?.value).toBe('Original alias, Merged alias');
    expect(container.querySelector('textarea')?.value).toBe('Merged relationship');
    await click('Save');
    expect(transport.invoke).toHaveBeenNthCalledWith(3, 'update_memu_relationship', {
      id: 'A', name: 'Fictional A', entityType: 'person',
      aliases: ['Original alias', 'Merged alias'], relationship: 'Merged relationship',
    });
  });

  it('keeps an entity created in chat while the first list read is in flight', async () => {
    let finish!: (result: {entities: ReturnType<typeof entity>[]}) => void;
    transport.invoke.mockImplementation((cmd: string, args?: {id: string}) => {
      if (cmd === 'list_memu_entities') return new Promise(resolve => { finish = resolve; });
      if (cmd === 'get_memu_entity') return Promise.resolve(entity(args!.id));
      throw new Error(cmd);
    });
    await act(async () => { root.render(createElement(EntityManager)); });
    await act(async () => {
      transport.listeners.get('memu-entity-created')?.forEach(callback => callback(entity('New')));
      finish({entities: [entity('Earlier')]});
    });
    const list = container.querySelector('aside')!.textContent;
    expect(list).toContain('Fictional Earlier');
    expect(list).toContain('Fictional New');
  });
  it('updates the Entities list count when another sitting removes a linked memory', async () => {
    let linked = true;
    transport.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === 'list_memu_entities') return { entities: [entity('A', linked)] };
      if (cmd === 'get_memu_entity') return entity('A', linked);
      throw new Error(cmd);
    });
    await act(async () => { root.render(createElement(EntityManager)); });
    expect(container.querySelector('aside')?.textContent).toContain('1 memories');
    linked = false;
    await act(async () => { emitMemory('memu-memory-deleted'); });
    expect(container.querySelector('aside')?.textContent).toContain('0 memories');
  });
  it('refreshes deleted links on return, only once and without closing an edit', async () => {
    const dated = entity('A', true);
    transport.invoke.mockResolvedValueOnce({ ...dated, memories: [
      { ...dated.memories[0], happened_at: '2024-02-29T00:00:00+12:00' },
    ] }).mockResolvedValue(entity('A'));
    const render = (active: boolean) => act(async () => root.render(createElement(EntityReader, { entityId: 'A', active })));
    await render(true);
    expect(container.textContent).toContain('2024-02-29');
    await click('Edit');
    await render(false);
    await act(async () => { emitMemory('memu-memory-deleted'); emitMemory(); });
    expect(transport.invoke).toHaveBeenCalledTimes(1);
    await render(true);
    expect(transport.invoke).toHaveBeenCalledTimes(2);
    expect(container.textContent).not.toContain('Fresh fictional link');
    expect(container.querySelector('article input')).not.toBeNull();
    await act(async () => { emitMemory('memu-memory-deleted'); });
    expect(transport.invoke).toHaveBeenCalledTimes(3);
  });
  it('retries an initial entity-list outage', async () => {
    transport.invoke.mockRejectedValueOnce(new Error('Fictional service outage'))
      .mockResolvedValueOnce({ entities: [entity('A')] }).mockResolvedValueOnce(entity('A'));
    await act(async () => { root.render(createElement(EntityManager)); });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain('Fictional service outage');
    await click('Retry');
    expect(container.querySelector('article h1')?.textContent).toBe('Fictional A');
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it('keeps edited fields when making a relationship', async () => {
    transport.invoke.mockResolvedValueOnce(entity('A'));
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Edit');
    await act(async () => {
      const input = container.querySelector('article input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Fictional draft');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('Make relationship');
    expect(container.querySelector<HTMLInputElement>('article input')?.value).toBe('Fictional draft');
    expect(container.querySelector('textarea')).not.toBeNull();
  });

  it.each(['resolve', 'reject'])('ignores an obsolete merge preview that will %s', async outcome => {
    let finish!: (value: unknown) => void;
    let fail!: (error: Error) => void;
    transport.invoke.mockResolvedValueOnce(entity('A'))
      .mockResolvedValueOnce({ entities: [entity('B'), entity('C')] })
      .mockImplementationOnce(() => new Promise((resolve, reject) => { finish = resolve; fail = reject; }));
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Merge duplicate');
    await click('Preview merge');
    await act(async () => {
      const select = container.querySelector<HTMLSelectElement>('article select')!;
      select.value = 'C';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await act(async () => {
      if (outcome === 'reject') fail(new Error('Obsolete preview failed'));
      else finish({ can_merge: true, warnings: ['Obsolete preview'], conflicts: [], impact: {
        memory_count: 1, speaker_memory_count: 0, current_triple_count: 0,
        historical_triple_count: 0, category_titles: [], aliases: [], source_refs: [],
      } });
    });
    expect(container.textContent).not.toContain('Obsolete preview');
    expect(container.textContent).not.toContain('Keep Fictional A and merge selected');
  });

  it('locks creation fields and entity navigation until Create finishes', async () => {
    let finish!: (value: unknown) => void;
    transport.invoke.mockImplementation((command: string) => {
      if (command === 'list_memu_entities') return Promise.resolve({ entities: [entity('A')] });
      if (command === 'get_memu_entity') return Promise.resolve(entity('A'));
      if (command === 'create_memu_entity') return new Promise(resolve => { finish = resolve; });
      throw new Error(command);
    });
    await act(async () => { root.render(createElement(EntityManager)); });
    await click('Add');
    await act(async () => {
      const input = container.querySelector('form input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Fictional new entity');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { container.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    expect([...container.querySelectorAll<HTMLInputElement>('aside form input')].every(input => input.readOnly)).toBe(true);
    expect(container.querySelector<HTMLFieldSetElement>('main fieldset')?.disabled).toBe(true);
    expect([...container.querySelectorAll<HTMLButtonElement>('aside button')].every(button => button.disabled)).toBe(true);
    await act(async () => { finish(entity('A')); });
    expect(container.querySelector('aside form')).toBeNull();
    expect(container.querySelector<HTMLFieldSetElement>('main fieldset')?.disabled).toBe(false);
  });

  it('explicitly searches memories when attaching to an entity', async () => {
    transport.invoke.mockResolvedValueOnce(entity('A')).mockResolvedValueOnce([]);
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await act(async () => {
      const input = container.querySelector('form input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Fictional memory');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { container.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    expect(transport.invoke).toHaveBeenLastCalledWith('search_atoms_hybrid', {
      query: 'Fictional memory', limit: 8, memoryOnly: true, excludeEntityId: 'A',
    }, { workspace: false });
  });

  it.each(['success', 'failure'])('keeps submitted fields read-only until Save ends with %s', async outcome => {
    const original = { ...entity('A'), is_relationship: true };
    const saved = { ...original, name: 'Submitted fictional name' };
    let finish!: () => void;
    let fail!: (error: Error) => void;
    transport.invoke.mockImplementation((command: string) => {
      if (command === 'get_memu_entity') return Promise.resolve(saved);
      if (command === 'update_memu_relationship') return new Promise((resolve, reject) => {
        finish = () => resolve(saved);
        fail = reject;
      });
      throw new Error(command);
    });
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Edit');
    const fields = () => [...container.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('article input, article textarea')].slice(0, 4);
    expect(fields()).toHaveLength(4);
    expect(fields().every(input => !input.readOnly)).toBe(true);
    await click('Save');
    expect(fields().every(input => input.readOnly && !input.disabled)).toBe(true);
    await act(async () => { if (outcome === 'success') finish(); else fail(new Error('Fictional save failure')); });
    if (outcome === 'success') await click('Edit');
    else expect(container.textContent).toContain('Fictional save failure');
    expect(fields().every(input => !input.readOnly)).toBe(true);
    expect(fields()[0].value).toBe(saved.name);
  });

  it.each(['save', 'delete'])('protects entity selection while A completes %s', async action => {
    let finish!: () => void;
    let entities = [entity('A'), entity('C'), entity('B')];
    transport.invoke.mockImplementation((command: string, args: { id: string }) => {
      if (command === 'list_memu_entities') return Promise.resolve({ entities });
      if (command === 'get_memu_entity') return Promise.resolve(entity(args.id));
      if (command === 'update_memu_entity' || command === 'delete_memu_entity') {
        return new Promise(resolve => { finish = () => {
          if (action === 'delete') entities = entities.filter(row => row.id !== 'A');
          resolve({});
        }; });
      }
      throw new Error(command);
    });
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    await act(async () => { root.render(createElement(EntityManager)); });
    if (action === 'save') { await click('Edit'); await click('Save'); }
    else await click('Delete');
    const selectB = () => [...container.querySelectorAll<HTMLButtonElement>('aside button')].find(button => button.textContent?.startsWith('Fictional B'))!;
    expect(selectB().disabled).toBe(action === 'save');
    await act(async () => {
      selectB().click();
    });
    if (action === 'delete') {
      await click('Edit');
      await act(async () => {
        const input = container.querySelector('article input')!;
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Fictional B draft');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    }
    await act(async () => { finish(); });
    if (action === 'save') {
      expect(container.querySelector('article h1')?.textContent).toBe('Fictional A');
      await act(async () => { selectB().click(); });
    }
    expect(container.querySelector('article h1')?.textContent).toBe('Fictional B');
    expect([...container.querySelectorAll('aside button')].find(button => button.textContent?.startsWith('Fictional B'))?.className).toContain('bg-[var(--color-bg-hover)]');
    if (action === 'delete') expect(container.querySelector<HTMLInputElement>('article input')?.value).toBe('Fictional B draft');
  });

  it.each(['old-first', 'new-first'])('initializes from the latest read when an event overlaps mount (%s)', async order => {
    let old!: (value: ReturnType<typeof entity>) => void;
    let fresh!: (value: ReturnType<typeof entity>) => void;
    transport.invoke.mockImplementationOnce(() => new Promise(resolve => { old = resolve; }))
      .mockImplementationOnce(() => new Promise(resolve => { fresh = resolve; }));
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await act(async () => { emitMemory(); });
    for (const read of order === 'old-first' ? ['old', 'new'] : ['new', 'old']) {
      await act(async () => { if (read === 'old') old(entity('A')); else fresh(entity('A', true)); });
    }
    expect(container.textContent).toContain('Fresh fictional link');
    await click('Edit');
    expect(container.querySelector('input')?.value).toBe('Fictional A');
  });

  it.each(['resolve', 'reject'])('keeps entity drafts and the newest links when an older read will %s', async outcome => {
    let old!: (value: ReturnType<typeof entity>) => void;
    let fail!: (error: Error) => void;
    let fresh!: (value: ReturnType<typeof entity>) => void;
    transport.invoke.mockResolvedValueOnce({ ...entity('A'), is_relationship: true })
      .mockImplementationOnce(() => new Promise((resolve, reject) => { old = resolve; fail = reject; }))
      .mockImplementationOnce(() => new Promise(resolve => { fresh = resolve; }));
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Edit');
    await act(async () => {
      [...container.querySelectorAll('article input, article textarea')].slice(0, 4).forEach((input, index) => {
        const element = input as HTMLInputElement | HTMLTextAreaElement;
        const prototype = element.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(element, `Fictional draft ${index}`);
        element.dispatchEvent(new Event('input', { bubbles: true }));
      });
    });
    const article = container.querySelector('article')!;
    article.scrollTop = 83;
    await act(async () => { emitMemory(); emitMemory(); });
    await act(async () => { fresh(entity('A', true)); });
    await act(async () => { if (outcome === 'resolve') old(entity('A')); else fail(new Error('Obsolete read failed')); });
    expect(container.textContent).toContain('Fresh fictional link');
    expect(container.textContent).not.toContain('Obsolete read failed');
    expect([...container.querySelectorAll('article input, article textarea')].slice(0, 4).map(input => (input as HTMLInputElement).value))
      .toEqual([0, 1, 2, 3].map(index => `Fictional draft ${index}`));
    expect(article.scrollTop).toBe(83);
  });

  it.each([false, true])('handles an event during an explicit save refresh (read fails=%s)', async fails => {
    let finish!: (value: ReturnType<typeof entity>) => void;
    const saved = { ...entity('A'), name: 'Saved fictional name' };
    transport.invoke.mockResolvedValueOnce(entity('A')).mockResolvedValueOnce({});
    if (fails) transport.invoke.mockRejectedValueOnce(new Error('Fictional refresh failure'));
    else transport.invoke.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    transport.invoke.mockResolvedValueOnce({ ...entity('A', true), name: saved.name });
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Edit');
    await act(async () => {
      const input = container.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, saved.name);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('Save');
    if (fails) await act(async () => {
      const input = container.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'New fictional draft');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { emitMemory(); });
    if (fails) expect(container.querySelector('input')?.value).toBe('New fictional draft');
    else {
      await act(async () => { finish(entity('A')); });
      expect(container.querySelector('h1')?.textContent).toBe(saved.name);
    }
    expect(container.textContent).toContain('Fresh fictional link');
  });

  it('does not let a pre-merge link read erase the merged memory list', async () => {
    let finish!: (value: ReturnType<typeof entity>) => void;
    let reads = 0;
    transport.invoke.mockImplementation((command: string) => {
      if (command === 'get_memu_entity') {
        return ++reads === 1 ? Promise.resolve(entity('A')) : new Promise(resolve => { finish = resolve; });
      }
      if (command === 'list_memu_entities') return Promise.resolve({ entities: [entity('B')] });
      if (command === 'preview_memu_entity_merge') return Promise.resolve({
        can_merge: true, conflicts: [], warnings: [],
        impact: { memory_count: 1, speaker_memory_count: 0, current_triple_count: 1, historical_triple_count: 0, category_titles: [], aliases: [], source_refs: [] },
      });
      if (command === 'merge_memu_entities') return Promise.resolve(entity('A', true));
      throw new Error(command);
    });
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await act(async () => { emitMemory(); });
    await click('Merge duplicate');
    await click('Preview merge');
    await click('Keep Fictional A and merge selected');
    await act(async () => { finish(entity('A')); });
    expect(container.textContent).toContain('Fresh fictional link');
  });

  it.each(['resolve', 'reject'])('protects a reopened draft after Save ends while its superseding link read will %s', async outcome => {
    const saved = { ...entity('A'), name: 'Saved fictional name' };
    let finishSaveRead!: (value: ReturnType<typeof entity>) => void;
    let finishLinks!: (value: ReturnType<typeof entity>) => void;
    let failLinks!: (error: Error) => void;
    transport.invoke.mockResolvedValueOnce(entity('A')).mockResolvedValueOnce(saved)
      .mockImplementationOnce(() => new Promise(resolve => { finishSaveRead = resolve; }))
      .mockImplementationOnce(() => new Promise((resolve, reject) => { finishLinks = resolve; failLinks = reject; }));
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Edit');
    await act(async () => {
      const input = container.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, saved.name);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('Save');
    await act(async () => { emitMemory(); });
    await act(async () => { finishSaveRead(saved); });
    await click('Edit');
    await act(async () => {
      const input = container.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'New unsaved fictional draft');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      if (outcome === 'resolve') finishLinks({ ...entity('A', true), name: saved.name });
      else failLinks(new Error('Fictional link read failed'));
    });
    expect(container.querySelector('input')?.value).toBe('New unsaved fictional draft');
    if (outcome === 'resolve') {
      expect(container.textContent).toContain('Fresh fictional link');
      expect(container.querySelector('h1')?.textContent).toBe(saved.name);
      await click('Cancel');
      await click('Edit');
      expect(container.querySelector('input')?.value).toBe(saved.name);
    } else expect(container.textContent).toContain('Fictional link read failed');
  });

  it('keeps dirty entity prose through its own detach and full refresh', async () => {
    const original = { ...entity('A', true), is_relationship: true };
    transport.invoke.mockResolvedValueOnce(original).mockResolvedValueOnce({})
      .mockResolvedValueOnce({ ...entity('A'), is_relationship: true });
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Edit');
    await act(async () => {
      [...container.querySelectorAll('article input, article textarea')].slice(0, 4).forEach((input, index) => {
        const prototype = input.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(input, `Fictional draft ${index}`);
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    });
    await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="Detach memory"]')!.click(); });
    expect(container.textContent).not.toContain('Fresh fictional link');
    expect([...container.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('article input, article textarea')].slice(0, 4).map(input => input.value))
      .toEqual([0, 1, 2, 3].map(index => `Fictional draft ${index}`));
  });

  it('seeds promotion from canonical fields and discards it only on Cancel', async () => {
    transport.invoke.mockResolvedValueOnce(entity('A'));
    await act(async () => { root.render(createElement(EntityReader, { entityId: 'A' })); });
    await click('Make relationship');
    expect([...container.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('article input, article textarea')].slice(0, 4).map(input => input.value))
      .toEqual(['Fictional A', 'person', 'Original alias', 'Original prose']);
    await act(async () => {
      const input = container.querySelector('input')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'Discarded fictional promotion');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await click('Cancel');
    await click('Edit');
    expect(container.querySelector('input')?.value).toBe('Fictional A');
    expect(container.querySelector('textarea')).toBeNull();
  });
});
