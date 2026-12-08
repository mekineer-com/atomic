import { beforeEach, describe, expect, it, vi } from 'vitest';

const { readCache, writeCache, invoke } = vi.hoisted(() => ({
  readCache: vi.fn(),
  writeCache: vi.fn(),
  invoke: vi.fn(),
}));

vi.mock('../lib/cache/idb', () => ({
  cacheKey: (kind: string, dbId: string) => `${kind}:${dbId}`,
  readCache,
  writeCache,
}));
vi.mock('../lib/transport', () => {
  const transport = { invoke };
  return { getTransport: () => transport };
});

import { reconcileMemoryCreation, useAtomsStore, type AtomWithTags, type MemoryCreatedEvent } from './atoms';
import { useDatabasesStore } from './databases';
import { useTagsStore } from './tags';
import { useUIStore } from './ui';

describe('integrated cache isolation', () => {
  beforeEach(() => {
    sessionStorage.clear();
    readCache.mockReset();
    writeCache.mockReset();
    invoke.mockReset();
    useAtomsStore.getState().reset();
    useTagsStore.getState().reset();
    useDatabasesStore.setState({ activeId: 'test-db' });
  });

  it('does not insert a late Workspace creation into the Memories list', async () => {
    useUIStore.setState({ knowledgeSource: 'workspace' });
    let finish!: (value: unknown) => void;
    invoke.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const creating = useAtomsStore.getState().createAtom('');
    useUIStore.setState({ knowledgeSource: 'memories' });
    finish({ id: 'workspace:late' });
    await expect(creating).resolves.toMatchObject({ id: 'workspace:late' });
    expect(useAtomsStore.getState().atoms).toEqual([]);
    expect(useAtomsStore.getState().totalCount).toBe(0);
  });

  it('bypasses database-only cache reads and writes in OpenAlma mode', async () => {
    sessionStorage.setItem('openalma.user', 'TestOwner');
    sessionStorage.setItem('openalma.soul', 'TestSoul');
    invoke.mockImplementation((command: string) => Promise.resolve(
      command === 'list_atoms'
        ? { atoms: [], total_count: 0, next_cursor: null, next_cursor_id: null }
        : [],
    ));

    await Promise.all([
      useAtomsStore.getState().hydrateFromCache(),
      useTagsStore.getState().hydrateFromCache(),
      useAtomsStore.getState().fetchAtoms(),
      useTagsStore.getState().fetchTags(),
    ]);

    expect(readCache).not.toHaveBeenCalled();
    expect(writeCache).not.toHaveBeenCalled();
  });

  it('shares the initial detail read between consumers of one creation notification', async () => {
    const change = { atom: { id: 'memory:kite', approved_at: null }, user_id: 'TestOwner', soul_id: 'TestSoul' } as MemoryCreatedEvent;
    invoke.mockResolvedValueOnce(change.atom);
    const memories = vi.fn();
    const approvals = vi.fn();

    await Promise.all([
      reconcileMemoryCreation(change, () => true, memories),
      reconcileMemoryCreation(change, () => true, approvals),
    ]);

    expect(invoke).toHaveBeenCalledExactlyOnceWith('get_atom', { id: change.atom.id }, { workspace: false });
    expect(memories).toHaveBeenCalledExactlyOnceWith(change.atom);
    expect(approvals).toHaveBeenCalledExactlyOnceWith(change.atom);
  });

  it('does not lose a committed episode to an older filtered list snapshot', async () => {
    sessionStorage.setItem('openalma.user', 'TestOwner');
    sessionStorage.setItem('openalma.soul', 'TestSoul');
    useUIStore.setState({ knowledgeSource: 'memories' });
    const atom = {
      id: 'memory:kite', source: 'episode', approved_at: null, published_at: '2026-12-06',
      updated_at: '2026-12-08T10:00:00Z', tags: [{ id: 'category:observatory' }],
    } as AtomWithTags;
    let finish!: (value: unknown) => void;
    invoke.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
      .mockResolvedValueOnce({ atoms: [atom], total_count: 1 });
    const loading = useAtomsStore.getState().fetchAtomsByTag('category:observatory');
    useAtomsStore.getState().applyMemoryCreation({ ...atom, id: 'memory:unfiled', tags: [] });
    expect(useAtomsStore.getState().atoms).toEqual([]);
    useAtomsStore.getState().applyMemoryCreation(atom);
    finish({ atoms: [], total_count: 0 });
    await loading;
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenLastCalledWith('list_atoms', expect.objectContaining({ tagId: 'category:observatory' }));
    expect(useAtomsStore.getState()).toMatchObject({ atoms: [atom], totalCount: 1, currentOffset: 1 });
  });
});
