import { lazy, Suspense, useState, useEffect, useCallback, useMemo, useRef, type FormEvent } from 'react';
import { ChevronDown, Trash2 } from 'lucide-react';
import { openExternalUrl } from '../../lib/platform';
import { Modal } from '../ui/Modal';
import { Input } from '../ui/Input';
import { TagChip } from '../tags/TagChip';
import { TagSelector } from '../tags/TagSelector';
import { MiniGraphPreview } from '../canvas/MiniGraphPreview';
import { dossierAtom, matchesMemoryScope, useAtomsStore, type AtomWithTags, type DossierChangeEvent, type SemanticSearchResult, type SimilarAtomResult } from '../../stores/atoms';
import { useTagsStore } from '../../stores/tags';
import { useUIStore } from '../../stores/ui';
import { useCanvasStore } from '../../stores/canvas';
import { useInlineEditor } from '../../hooks';
import { formatDate } from '../../lib/date';
import { getTransport } from '../../lib/transport';
import type { EntityMergedEvent } from '../../lib/transport/types';
import { findSimilarAtoms } from '../../lib/api';
import { readerEditorActions } from '../../lib/reader-editor-bridge';
import { currentIdentity } from '../../lib/openalma-identity';
import { DossierMarkdown, MemoryReferences, MemoryCitationLinks } from '../memu/DossierMarkdown';
import { MemoryEntityControls } from '../memu/EntityManager';
import { MemoryDay, MemorySource, MemoryType } from '../memu/MemoryDay';
import { atomLinkExtension, type AtomLinkSuggestion, type AtomLinkSuggestionSource } from '../../editor/atom-links';
import { placeholder } from '@codemirror/view';
import type {
  AtomicCodeMirrorEditorHandle,
  AtomicCodeMirrorEditorProps,
} from '@atomic-editor/editor';

// Lazy-load the editor module AND the curated code-languages
// registry together. Pinning both inside the same dynamic boundary
// keeps them in one lazy chunk, and wrapping the base component
// lets us pass the default `codeLanguages` without every call site
// having to know about the sub-path import.
const AtomicCodeMirrorEditor = lazy(async () => {
  const [mod, langs] = await Promise.all([
    import('@atomic-editor/editor'),
    import('@atomic-editor/editor/code-languages'),
  ]);
  const Base = mod.AtomicCodeMirrorEditor;
  const DEFAULT_LANGUAGES = langs.ATOMIC_CODE_LANGUAGES;
  const Wrapped = (props: AtomicCodeMirrorEditorProps) => (
    <Base
      {...props}
      codeLanguages={props.codeLanguages ?? DEFAULT_LANGUAGES}
    />
  );
  return { default: Wrapped };
});

const atomDetailCache = new Map<string, AtomWithTags>();
const readerScrollPositions = new Map<string, number>();

function memuEditableFieldsChanged(before: AtomWithTags, after: AtomWithTags): boolean {
  if (before.content !== after.content) return true;
  if (before.id.startsWith('memory:')) return Boolean(before.historical) !== Boolean(after.historical)
    || before.published_at !== after.published_at || before.source !== after.source
    || before.source_role !== after.source_role || before.speaker_label !== after.speaker_label;
  if (!before.id.startsWith('category:')) return false;
  return before.title !== after.title
    || (before.description ?? '') !== (after.description ?? '')
    || (before.category_kind ?? 'topic') !== (after.category_kind ?? 'topic');
}

function isStaleSummaryError(error: unknown): boolean {
  return String(error).includes('summary_snapshot_stale');
}

function isMissingMemoryError(error: unknown): boolean {
  const message = String(error).toLowerCase();
  return message.includes('memory not found') || message.includes('category not found');
}

function DossierMembershipControls({
  atom,
  disabled = false,
  onUpdated,
  onReload,
  onOpen,
}: {
  atom: AtomWithTags;
  disabled?: boolean;
  onUpdated: (atom: AtomWithTags) => void;
  onReload: () => Promise<void>;
  onOpen: (id: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<SemanticSearchResult[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const members = atom.members ?? [];
  const memberGroups = [
    ['Cited in dossier prose', members.filter(member => member.cited)],
    ['Other attached memories', members.filter(member => !member.cited)],
  ] as const;
  const readOnly = disabled || atom.anchor_role != null;

  const change = async (memoryId: string, attached: boolean) => {
    if (atom.summaries_revision == null) {
      setError('Dossier revision is unavailable. Reload and try again.');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const updated = await getTransport().invoke<AtomWithTags>(
        attached ? 'attach_memu_category_memory' : 'detach_memu_category_memory',
        {
          categoryId: atom.id,
          memoryId,
          displayedSummary: atom.content,
          displayedTitle: atom.title,
          displayedDescription: atom.description ?? '',
          summariesRevision: atom.summaries_revision,
        },
      );
      onUpdated(updated);
      setQuery('');
      setResults([]);
    } catch (reason) {
      setError(String(reason));
      await onReload().catch(() => undefined);
    } finally {
      setBusy(false);
    }
  };

  const search = async (event: FormEvent) => {
    event.preventDefault();
    if (!query.trim()) return;
    setError(null);
    try {
      setResults(await getTransport().invoke<SemanticSearchResult[]>('search_atoms_hybrid', {
        query,
        limit: 8,
        memoryOnly: true,
        excludeCategoryId: atom.id,
      }, { workspace: false }));
    } catch (reason) {
      setError(String(reason));
    }
  };

  return (
    <section className="mt-4 border-t border-[var(--color-border)] pt-4">
      <button type="button" onClick={() => setExpanded(value => !value)} className="flex w-full items-center justify-between text-left text-sm font-medium text-[var(--color-text-primary)]">
        <span>Memories in this dossier ({members.length})</span>
        <ChevronDown className={`h-4 w-4 transition-transform ${expanded ? 'rotate-180' : ''}`} />
      </button>
      {expanded && (
        <div className="mt-3 space-y-2">
          {readOnly && <p className="text-xs text-[var(--color-text-tertiary)]">Membership is managed by consolidation.</p>}
          {memberGroups.map(([label, group]) => group.length > 0 && (
            <div key={label} className="space-y-2">
              <h3 className="text-xs font-medium text-[var(--color-text-tertiary)]">{label}</h3>
              {group.map(member => (
                <div key={member.memory_id} className="flex items-start gap-2 rounded border border-[var(--color-border)] p-2 text-xs">
                  <button type="button" onClick={() => onOpen(member.id)} className="min-w-0 flex-1 text-left hover:text-[var(--color-accent)]">
                    <span className="mr-2 text-[var(--color-text-tertiary)]">{member.memory_ref ?? 'Unnumbered'} · {member.status}</span>
                    <span>{member.summary}</span>
                  </button>
                  {!readOnly && <button type="button" disabled={busy || member.cited} title={member.cited ? `Remove ${member.memory_ref} from dossier text first` : 'Detach memory'} onClick={() => void change(member.memory_id, false)} className="text-[var(--color-text-tertiary)] enabled:hover:text-red-400 disabled:cursor-not-allowed disabled:opacity-40">Detach</button>}
                </div>
              ))}
            </div>
          ))}
          {members.length === 0 && <p className="text-xs text-[var(--color-text-tertiary)]">No memories attached.</p>}
          {!readOnly && <form onSubmit={search} className="flex gap-2">
            <input value={query} onChange={event => setQuery(event.target.value)} placeholder="Find a memory or enter M#" className="min-w-0 flex-1 rounded border border-[var(--color-border)] bg-[var(--color-bg-primary)] px-2 py-1.5 text-xs outline-none focus:border-[var(--color-accent)]" />
            <button type="submit" disabled={busy} className="rounded border border-[var(--color-border)] px-2 py-1.5 text-xs disabled:opacity-50">Search</button>
          </form>}
          {!readOnly && results.map(memory => (
            <div key={memory.id} title={memory.content} className="flex items-center gap-2 rounded px-2 py-1.5 text-xs hover:bg-[var(--color-bg-hover)]">
              <span className="min-w-0 flex-1">{memory.title || memory.snippet}</span>
              <button type="button" onClick={() => onOpen(memory.id)} className="text-[var(--color-text-tertiary)] hover:text-[var(--color-text-primary)]">Open</button>
              <button type="button" disabled={busy} onClick={() => void change(memory.id, true)} className="text-[var(--color-accent)] disabled:opacity-50">Attach</button>
            </div>
          ))}
          {error && <p className="text-xs text-red-400">{error}</p>}
        </div>
      )}
    </section>
  );
}

interface AtomReaderProps {
  atomId: string;
  viewKey: string;
  highlightText?: string | null;
  initialEditing?: boolean;
  tabId?: string;
  active?: boolean;
  // Current history entry, even when its tab is inactive.
  current?: boolean;
  retired?: boolean;
}

export function AtomReader({
  atomId,
  viewKey,
  highlightText,
  initialEditing,
  tabId,
  active = true,
  current = true,
  retired = false,
}: AtomReaderProps) {
  const identity = currentIdentity();
  const memoryReader = atomId.startsWith('memory:');
  const categoryReader = atomId.startsWith('category:');
  const memuReader = memoryReader || categoryReader;
  const cacheKey = identity && !memuReader ? `${identity.userId}\0${identity.soulId}\0${atomId}` : null;
  const deleteAtom = useAtomsStore(s => s.deleteAtom);
  const fetchTags = useTagsStore(s => s.fetchTags);
  const setSelectedTag = useUIStore(s => s.setSelectedTag);
  const overlayNavigate = useUIStore(s => s.overlayNavigate);
  const overlayDismiss = useUIStore(s => s.overlayDismiss);
  const removeAtomFromTabs = useUIStore(s => s.removeAtomFromTabs);
  const redirectAtomTabToFinding = useUIStore(s => s.redirectAtomTabToFinding);
  const retireTab = useUIStore(s => s.retireTab);
  const openReader = useUIStore(s => s.openReader);

  const [atom, setAtom] = useState<AtomWithTags | null>(() => cacheKey ? atomDetailCache.get(cacheKey) ?? null : null);
  const [isLoadingAtom, setIsLoadingAtom] = useState(() => !cacheKey || !atomDetailCache.has(cacheKey));
  const [showLoading, setShowLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const lastFetchedAt = useRef<string | null>(null);
  const atomRef = useRef(atom);
  const dirtyRef = useRef(false);
  const savingRef = useRef(false);
  const retiredRef = useRef(retired);
  const currentRef = useRef(current);
  const activeRef = useRef(active);
  const loadGeneration = useRef(0);
  const refreshRequest = useRef(0);
  const refreshPending = useRef(false);
  const [currentAvailable, setCurrentAvailable] = useState(true);
  atomRef.current = atom;
  retiredRef.current ||= retired;
  currentRef.current = current;
  activeRef.current = active;

  const fetchCurrentAtom = useCallback(
    () => getTransport().invoke<AtomWithTags | null>('get_atom_by_id', { id: atomId }),
    [atomId],
  );

  const retire = useCallback((available: boolean) => {
    if (memuReader && !currentRef.current) return;
    setCurrentAvailable(available);
    if (tabId) {
      retiredRef.current = true;
      retireTab(tabId);
    }
  }, [memuReader, retireTab, tabId]);

  const refreshAtom = useCallback(async (committedAtom?: AtomWithTags) => {
    if (retiredRef.current || !currentRef.current) return;
    if (savingRef.current || (memuReader && !activeRef.current)) {
      refreshPending.current = true;
      ++refreshRequest.current;
      return;
    }
    refreshPending.current = false;
    const generation = loadGeneration.current;
    const request = ++refreshRequest.current;
    const startingAtom = atomRef.current;
    const superseded = () => generation !== loadGeneration.current || request !== refreshRequest.current
      || retiredRef.current || !currentRef.current || atomRef.current !== startingAtom;
    const fetchedAtom = committedAtom ?? await fetchCurrentAtom().catch(error => {
      if (superseded()) return null;
      if (isMissingMemoryError(error)) return null;
      setLoadError(String(error));
      setIsLoadingAtom(false);
      throw error;
    });
    if (superseded()) return;
    if (savingRef.current) {
      refreshPending.current = true;
      return;
    }
    const currentAtom = atomRef.current;
    setLoadError(null);
    if (tabId && dirtyRef.current && currentAtom && (!fetchedAtom || memuEditableFieldsChanged(currentAtom, fetchedAtom))) {
      retire(Boolean(fetchedAtom && !fetchedAtom.historical));
      return;
    }
    if (fetchedAtom && cacheKey) atomDetailCache.set(cacheKey, fetchedAtom);
    else if (cacheKey) atomDetailCache.delete(cacheKey);
    atomRef.current = fetchedAtom;
    setAtom(fetchedAtom);
    lastFetchedAt.current = fetchedAtom?.updated_at ?? null;
    setIsLoadingAtom(false);
  }, [cacheKey, fetchCurrentAtom, memuReader, retire, tabId]);

  useEffect(() => {
    if (!memuReader) return;
    const transport = getTransport();
    const onUpdate = transport.subscribe<{ id: string; updated_at?: string }>('atom-updated', updated => {
      if (!updated.id.startsWith('memory:')) return;
      const displayed = atomRef.current;
      if (updated.id === atomId) {
        // The list store may also receive this event, but its payload lacks full detail.
        if (updated.updated_at) lastFetchedAt.current = updated.updated_at;
      } else if (memoryReader) {
        if (displayed && !displayed.related_memories?.some(link => link.id === updated.id)) return;
      } else if (!categoryReader || (displayed
        && !displayed.members?.some(member => member.id === updated.id)
        && !displayed.citations?.some(citation => `memory:${citation.memory_id}` === updated.id))) {
        return;
      }
      void refreshAtom().catch(console.error);
    });
    const onLink = memoryReader ? transport.subscribe('memu-memory-link-changed', (change: {
      user_id: string; soul_id: string; from: number; to: number;
    }) => {
      const ref = atomRef.current?.memory_ref;
      if (matchesMemoryScope(change) && (ref == null || ref === change.from || ref === change.to)) {
        void refreshAtom().catch(console.error);
      }
    }) : null;
    const onReview = transport.subscribe<DossierChangeEvent>('memu-reviews-changed', change => {
      if (memoryReader) {
        // A prose change can add the first citation, so existing usages cannot filter it.
        if (change.memory_id == null || change.memory_id === atomId) void refreshAtom().catch(console.error);
      } else if (change.category_id === atomId) {
        if (change.summaries_revision < (atomRef.current?.summaries_revision ?? 0)) return;
        void refreshAtom(dossierAtom(change)).catch(console.error);
      }
    });
    // The published root ID may omit deleted predecessors and their links.
    const onDelete = transport.subscribe('memu-memory-deleted', () => {
      void refreshAtom().catch(console.error);
    });
    const onMerge = memoryReader ? transport.subscribe<EntityMergedEvent>('memu-entity-merged', ({ keep_id, duplicate_id }) => {
      const displayed = atomRef.current;
      if (!displayed || displayed.speaker_id === `entity:${duplicate_id}`
        || displayed.entity_ids?.some(id => id === `entity:${keep_id}` || id === `entity:${duplicate_id}`)) {
        void refreshAtom().catch(console.error);
      }
    }) : null;
    return () => { onUpdate(); onLink?.(); onReview(); onDelete(); onMerge?.(); };
  }, [atomId, categoryReader, memoryReader, memuReader, refreshAtom]);

  // Watch the atoms store for updates to the currently viewed atom
  const storeAtom = useAtomsStore((s) =>
    s.atoms.find((a) => a.id === atomId)
  );

  // Fetch atom from database
  useEffect(() => {
    currentRef.current = current;
    if (memuReader && !current) return;
    const generation = loadGeneration.current;
    const cached = cacheKey ? atomDetailCache.get(cacheKey) : null;
    if (cached) {
      setAtom(cached);
      lastFetchedAt.current = cached.updated_at;
      setIsLoadingAtom(false);
      setShowLoading(false);
      return;
    }
    // Revalidating retained history must not unmount its existing draft.
    setIsLoadingAtom(!memuReader || !atomRef.current);
    setShowLoading(false);

    // Only show loading indicator if fetch takes longer than 200ms
    const loadingTimer = setTimeout(() => {
      if (generation === loadGeneration.current) setShowLoading(true);
    }, 200);

    const reading = refreshAtom();
    const request = refreshRequest.current;
    reading
      .then(() => {
        if (generation !== loadGeneration.current) return;
        clearTimeout(loadingTimer);
        if (request === refreshRequest.current && !refreshPending.current) setIsLoadingAtom(false);
      })
      .catch((error) => {
        if (generation !== loadGeneration.current) return;
        clearTimeout(loadingTimer);
        console.error('Failed to fetch atom:', error);
        if (!memuReader || !atomRef.current) setAtom(null);
        setIsLoadingAtom(false);
        // atom loaded
      });

    return () => {
      clearTimeout(loadingTimer);
      if (memuReader) {
        currentRef.current = false;
        loadGeneration.current += 1;
      }
    };
  }, [atomId, cacheKey, refreshAtom, current, memuReader]);

  useEffect(() => {
    if (active && current && refreshPending.current) void refreshAtom().catch(console.error);
  }, [active, current, refreshAtom]);

  // Re-fetch when store summary changes (e.g., after tag extraction)
  const storeAtomUpdatedAt = storeAtom?.updated_at;
  useEffect(() => {
    if (storeAtomUpdatedAt && !isLoadingAtom && storeAtomUpdatedAt !== lastFetchedAt.current) {
      lastFetchedAt.current = storeAtomUpdatedAt;
      if (!retired) refreshAtom().catch(console.error);
    }
  }, [storeAtomUpdatedAt, isLoadingAtom, refreshAtom, retired]);

  // Refresh the open reader immediately when tagging completes for this atom.
  // The list store gets its status update from the global event hook, but the
  // reader owns full atom details and needs its own refresh to pick up new tags.
  useEffect(() => {
    const transport = getTransport();
    return transport.subscribe<{ atom_id: string }>('tagging-complete', (payload) => {
      if (payload.atom_id !== atomId) return;
      if (!retired) refreshAtom().catch(console.error);
    });
  }, [atomId, refreshAtom, retired]);

  // If the fetched atom turns out to be a report finding (`kind = 'report'`),
  // redirect to the specialized FindingReader view. The generic atom reader
  // can't render `[N]` citation popovers, and findings are conceptually
  // read-only output not the user's own captures. This covers any path that
  // reached us via `/atoms/:id` for a finding atom — semantic search hits,
  // stale links from before the reports view existed, etc. The redirect
  // morphs the active tab in place + URL-replaces, so neither the tab
  // strip nor the browser back stack accumulates a dead /atoms/:id entry.
  useEffect(() => {
    if (atom?.kind === 'report') {
      redirectAtomTabToFinding(atomId);
    }
  }, [atom, atomId, redirectAtomTabToFinding]);

  return (
    <div className="h-full bg-[var(--color-bg-main)]">
      {isLoadingAtom ? (
        showLoading ? (
          <div className="flex items-center justify-center h-full text-[var(--color-text-secondary)]">
            Loading...
          </div>
        ) : null
      ) : !atom && loadError ? (
        <div role="alert" className="flex h-full flex-col items-center justify-center gap-3 text-sm text-red-400">
          <p>{loadError}</p>
          <button disabled={retired} onClick={() => { setIsLoadingAtom(true); setShowLoading(true); void refreshAtom().catch(() => undefined); }} className="rounded border px-3 py-1.5">Retry</button>
        </div>
      ) : !atom ? (
        <div className="flex items-center justify-center h-full text-[var(--color-text-secondary)]">
          Atom not found
        </div>
      ) : (
        <AtomReaderContent
          atom={atom}
          scrollKey={viewKey}
          highlightText={highlightText}
          initialEditing={initialEditing}
          active={active}
          retired={retired}
          currentAvailable={currentAvailable}
          onDirtyChange={(dirty) => { dirtyRef.current = dirty; }}
          onSavingChange={(saving) => {
            savingRef.current = saving;
            if (!saving && refreshPending.current) void refreshAtom().catch(console.error);
          }}
          onConflict={retire}
          onFetchCurrent={fetchCurrentAtom}
          onOpenCurrent={async () => {
            try {
              const current = await fetchCurrentAtom();
              if (!current || current.historical) {
                setCurrentAvailable(false);
                return;
              }
            } catch (error) {
              if (isMissingMemoryError(error)) {
                setCurrentAvailable(false);
                return;
              }
              throw error;
            }
            if (cacheKey) atomDetailCache.delete(cacheKey);
            openReader(atomId, undefined, { newTab: true });
          }}
          onDismiss={overlayDismiss}
          onDelete={async () => {
            if (memoryReader) {
              const generation = loadGeneration.current;
              await getTransport().invoke('delete_memory', { id: atomId, displayed_summary: atom.content });
              if (generation !== loadGeneration.current || !currentRef.current || retiredRef.current) return;
              const ui = useUIStore.getState();
              const tab = ui.tabs.find(tab => tab.id === tabId);
              const entry = tab?.stack[tab.stackIndex];
              if (tabId && (entry?.type !== 'atom' || entry.atomId !== atomId)) return;
              refreshPending.current = false;
              atomRef.current = null;
              setAtom(null);
              if (tab?.stack.length === 1) ui.closeTab(tab.id);
              else if (tab && ui.activeTabId === tab.id) {
                // Keep other histories (and their mounted drafts) in this tab.
                if (tab.stackIndex > 0) ui.tabBack();
                else ui.tabForward();
              } else if (!tabId && activeRef.current) {
                overlayDismiss();
              }
              return;
            }
            await deleteAtom(atomId, { workspace: true });
            await fetchTags();
            if (cacheKey) atomDetailCache.delete(cacheKey);
            setAtom(null);
            removeAtomFromTabs(atomId);
          }}
          onTagClick={(tagId) => {
            if (retiredRef.current) return;
            setSelectedTag(tagId);
            overlayDismiss();
          }}
          onRelatedAtomClick={(id, opts) => {
            if (!retiredRef.current) overlayNavigate({ type: 'reader', atomId: id }, opts);
          }}
          onViewGraph={(opts) => {
            if (!retiredRef.current) overlayNavigate({ type: 'graph', atomId }, opts);
          }}
          onAtomUpdated={(updated) => {
            if (retiredRef.current || (memuReader && !currentRef.current)) return;
            if (tabId && dirtyRef.current && atomRef.current && memuEditableFieldsChanged(atomRef.current, updated)) {
              retire(!updated.historical);
              return;
            }
            atomRef.current = updated;
            if (cacheKey) atomDetailCache.set(cacheKey, updated);
            setAtom(updated);
          }}
          onReload={refreshAtom}
        />
      )}
    </div>
  );
}

interface AtomReaderContentProps {
  atom: AtomWithTags;
  scrollKey: string;
  highlightText?: string | null;
  initialEditing?: boolean;
  active: boolean;
  retired: boolean;
  currentAvailable: boolean;
  onDirtyChange: (dirty: boolean) => void;
  onSavingChange: (saving: boolean) => void;
  onConflict: (currentAvailable: boolean) => void;
  onFetchCurrent: () => Promise<AtomWithTags | null>;
  onOpenCurrent: () => void | Promise<void>;
  onDismiss: () => void;
  onDelete: () => Promise<void>;
  onTagClick: (tagId: string) => void;
  onRelatedAtomClick: (atomId: string, opts?: { newTab?: boolean }) => void;
  onViewGraph: (opts?: { newTab?: boolean }) => void;
  onAtomUpdated?: (atom: AtomWithTags) => void;
  onReload: () => Promise<void>;
}

function AtomReaderContent({
  atom, scrollKey, highlightText, initialEditing, active, retired, currentAvailable,
  onDirtyChange, onSavingChange, onConflict, onFetchCurrent, onOpenCurrent,
  onDismiss, onDelete, onTagClick, onRelatedAtomClick, onViewGraph, onAtomUpdated, onReload,
}: AtomReaderContentProps) {
  const readerTheme = useUIStore(s => s.readerTheme);
  const isEditing = useUIStore(s => s.readerState.editing);
  const setReaderEditing = useUIStore(s => s.setReaderEditing);
  const setReaderSaveStatus = useUIStore(s => s.setReaderSaveStatus);
  const retryTagging = useAtomsStore(s => s.retryTagging);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const editorHandleRef = useRef<AtomicCodeMirrorEditorHandle | null>(null);
  const [showDeleteModal, setShowDeleteModal] = useState(false);
  const [isDeleting, setIsDeleting] = useState(false);
  const [showTagSelector, setShowTagSelector] = useState(false);
  const isMemuMemory = atom.id.startsWith('memory:');
  const historical = isMemuMemory && atom.historical === true;
  const isMemuCategory = atom.id.startsWith('category:');
  const isMemuEntity = atom.id.startsWith('entity:');
  const isMemuAtom = isMemuMemory || isMemuCategory || isMemuEntity;
  const memoryIsCited = atom.dossier_usages?.some(usage => usage.cited) ?? false;
  const [memuTitle, setMemuTitle] = useState(atom.title);
  const [memuDescription, setMemuDescription] = useState(atom.description ?? '');
  const [memuKind, setMemuKind] = useState<'lore' | 'topic' | 'goal'>(atom.category_kind ?? 'topic');
  const [memuSummary, setMemuSummary] = useState(atom.content);
  const savedDay = atom.published_at?.slice(0, 10) ?? '';
  const [day, setDay] = useState(savedDay);
  const dayEdited = isMemuMemory && day !== savedDay;
  const [memoryType, setMemoryType] = useState(atom.source ?? '');
  const typeEdited = isMemuMemory && memoryType !== (atom.source ?? '');
  const [memuEditing, setMemuEditing] = useState(Boolean(initialEditing));
  const [memuStatus, setMemuStatus] = useState<'idle' | 'saving'>('idle');
  const [memuError, setMemuError] = useState<string | null>(null);
  const restoreScroll = useCallback((node: HTMLDivElement | null) => {
    if (node) node.scrollTop = readerScrollPositions.get(scrollKey) ?? 0;
  }, [scrollKey]);
  const memuSummaryEdited = memuSummary !== atom.content;
  const memuCategoryEdited = isMemuCategory && (
    memuTitle !== atom.title
    || memuDescription !== (atom.description ?? '')
    || memuKind !== (atom.category_kind ?? 'topic')
  );
  const memuEdited = memuSummaryEdited || memuCategoryEdited || dayEdited || typeEdited;
  const memuSummaryApproved = isMemuMemory
    ? Boolean(atom.approved_at)
    : isMemuCategory
      && atom.approved_summary === atom.content
      && atom.approved_description === (atom.description ?? '');
  const memuPrimaryDisabled = retired || historical || memuStatus !== 'idle' || (memuSummaryApproved && !memuEdited);
  const memuPrimaryLabel = memuStatus === 'saving'
    ? 'Saving...'
    : (memuSummaryApproved ? 'Save' : (memuEdited ? 'Save + approve' : 'Approve'));

  const {
    editContent, editSourceUrl, editTags, saveStatus,
    editorRevision,
    startEditing, setEditContent, setEditSourceUrl, setEditTags, saveNow, flushDraft,
  } = useInlineEditor({ atom, onAtomUpdated, readOnly: isMemuAtom });
  const isTaggingInFlight = atom.tagging_status === 'pending' || atom.tagging_status === 'processing';

  useEffect(() => {
    if (retired) return;
    setMemuTitle(atom.title);
    setMemuDescription(atom.description ?? '');
    setMemuKind(atom.category_kind ?? 'topic');
    setMemuSummary(atom.content);
    setDay(savedDay);
    setMemoryType(atom.source ?? '');
    setMemuError(null);
  }, [atom.id, atom.title, atom.description, atom.category_kind, atom.content, atom.source, savedDay, retired]);

  useEffect(() => {
    onDirtyChange(memuEdited);
  }, [memuEdited, onDirtyChange]);

  const runMemuMutation = useCallback(async (
    command: 'update_memory_summary' | 'update_category_summary' | 'approve_memory' | 'approve_category',
    args: Record<string, unknown>,
  ): Promise<AtomWithTags | null> => {
    const attempt = async (baseline: AtomWithTags, retry: boolean): Promise<AtomWithTags | null> => {
      try {
        return await getTransport().invoke<AtomWithTags>(command, {
          id: atom.id,
          ...args,
          displayed_summary: baseline.content,
          ...(isMemuCategory ? {
            summaries_revision: baseline.summaries_revision,
            displayed_title: baseline.title,
            displayed_description: baseline.description ?? '',
          } : {}),
        });
      } catch (error) {
        if (retry && isMemuCategory && isStaleSummaryError(error)) {
          let current: AtomWithTags | null;
          try {
            current = await onFetchCurrent();
          } catch (fetchError) {
            setMemuError(String(fetchError));
            return null;
          }
          if (!current) {
            onConflict(false);
            return null;
          }
          if (!memuEditableFieldsChanged(atom, current)) return attempt(current, false);
          onConflict(!current.historical);
          return null;
        }
        if (isStaleSummaryError(error) || isMissingMemoryError(error)) {
          onConflict(!isMissingMemoryError(error));
          return null;
        }
        setMemuError(String(error));
        return null;
      }
    };
    return attempt(atom, true);
  }, [atom, isMemuCategory, onConflict, onFetchCurrent]);

  const handleAutoTag = useCallback(async () => {
    await retryTagging(atom.id, { workspace: !isMemuAtom });
    onAtomUpdated?.({ ...atom, tagging_status: 'pending' });
  }, [retryTagging, atom, isMemuAtom, onAtomUpdated]);

  const saveMemuSummary = useCallback(async () => {
    if (memuPrimaryDisabled || (!isMemuMemory && !isMemuCategory)) return;
    const changes = {
      ...(memuSummaryEdited ? { summary: memuSummary } : {}),
      ...(dayEdited ? { day: day || null } : {}),
      ...(typeEdited ? { memory_type: memoryType } : {}),
      ...(memuCategoryEdited && memuTitle !== atom.title ? { title: memuTitle } : {}),
      ...(memuCategoryEdited && memuDescription !== (atom.description ?? '') ? { description: memuDescription } : {}),
      ...(memuCategoryEdited && memuKind !== (atom.category_kind ?? 'topic') ? { kind: memuKind } : {}),
    };
    if (Object.keys(changes).length === 0) return;
    if (isMemuCategory && atom.summaries_revision == null) {
      setMemuError('Category changed or its revision is unavailable. Reload and try again.');
      return;
    }
    setMemuStatus('saving');
    onSavingChange(true);
    setMemuError(null);
    try {
      const updated = await runMemuMutation(
        isMemuMemory ? 'update_memory_summary' : 'update_category_summary',
        changes,
      );
      if (!updated) return;
      onDirtyChange(false);
      onAtomUpdated?.(updated);
      if (isMemuCategory) setMemuEditing(false);
    } finally {
      onSavingChange(false);
      setMemuStatus('idle');
    }
  }, [atom, day, dayEdited, memoryType, typeEdited, isMemuCategory, isMemuMemory, memuCategoryEdited, memuDescription, memuKind, memuPrimaryDisabled, memuSummary, memuSummaryEdited, memuTitle, onAtomUpdated, onDirtyChange, onSavingChange, runMemuMutation]);

  const approveMemuSummary = useCallback(async () => {
    if (memuPrimaryDisabled || (!isMemuMemory && !isMemuCategory)) return;
    if (isMemuCategory && atom.summaries_revision == null) {
      setMemuError('Category changed or its revision is unavailable. Reload and try again.');
      return;
    }
    setMemuStatus('saving');
    onSavingChange(true);
    setMemuError(null);
    try {
      const updated = await runMemuMutation(
        isMemuMemory ? 'approve_memory' : 'approve_category',
        {},
      );
      if (!updated) return;
      onDirtyChange(false);
      onAtomUpdated?.(updated);
    } finally {
      onSavingChange(false);
      setMemuStatus('idle');
    }
  }, [atom, isMemuCategory, isMemuMemory, memuPrimaryDisabled, onAtomUpdated, onDirtyChange, onSavingChange, runMemuMutation]);

  useEffect(() => {
    if (!active || retired) return;
    setReaderSaveStatus(saveStatus);
  }, [active, retired, saveStatus, setReaderSaveStatus]);

  useEffect(() => {
    if (!isMemuAtom && isEditing) startEditing();
  }, [isEditing, isMemuAtom, startEditing]);

  useEffect(() => {
    if (!isMemuAtom && !atom.content.trim() && !useUIStore.getState().readerState.editing) {
      setReaderEditing(true);
    }
  }, [atom.id, atom.content, isMemuAtom, setReaderEditing]);

  const flushDraftRef = useRef(flushDraft);
  useEffect(() => { flushDraftRef.current = flushDraft; }, [flushDraft]);

  const prevEditingRef = useRef(isEditing);
  const prevAtomIdRef = useRef(atom.id);
  useEffect(() => {
    if (isMemuAtom) return;
    const wasEditing = prevEditingRef.current;
    const sameAtom = prevAtomIdRef.current === atom.id;
    prevEditingRef.current = isEditing;
    prevAtomIdRef.current = atom.id;
    if (isEditing) {
      const id = requestAnimationFrame(() => editorHandleRef.current?.focus());
      return () => cancelAnimationFrame(id);
    }
    if (wasEditing && sameAtom) void flushDraftRef.current();
    containerRef.current?.focus({ preventScroll: true });
  }, [atom.id, isEditing, isMemuAtom]);

  useEffect(() => {
    if (!active || retired) return;
    const actions = {
      startEditing: () => {
        editorHandleRef.current?.focus();
      },
      stopEditing: async () => {
        await flushDraft();
      },
      undo: () => editorHandleRef.current?.undo(),
      redo: () => editorHandleRef.current?.redo(),
      openSearch: (query?: string) => editorHandleRef.current?.openSearch(query),
      closeSearch: () => editorHandleRef.current?.closeSearch(),
    };
    readerEditorActions.current = actions;
    return () => {
      if (readerEditorActions.current === actions) readerEditorActions.current = null;
    };
  }, [active, flushDraft, retired]);

  useEffect(() => {
    if (!active || retired) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && editorHandleRef.current?.isSearchOpen()) {
        e.preventDefault();
        readerEditorActions.current?.closeSearch();
        return;
      }

      if ((e.ctrlKey || e.metaKey) && e.key === 's') {
        e.preventDefault();
        if (isMemuAtom && memuPrimaryDisabled) return;
        void Promise.resolve(isMemuAtom ? (memuEdited ? saveMemuSummary() : (!memuSummaryApproved && approveMemuSummary())) : saveNow()).catch(() => undefined);
        return;
      }
      if (!isMemuAtom && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        editorHandleRef.current?.openSearch();
        return;
      }
      if (!isMemuAtom && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'e') {
        e.preventDefault();
        setReaderEditing(!isEditing);
        return;
      }
      if (
        !isMemuAtom && e.key === 'i' && !isEditing && !showDeleteModal &&
        !e.metaKey && !e.ctrlKey && !e.altKey && !isTypingTarget(e.target)
      ) {
        e.preventDefault();
        setReaderEditing(true);
        return;
      }
      if (e.key === 'Escape' && !showDeleteModal) {
        e.preventDefault();
        if (!isMemuAtom && isEditing) {
          setReaderEditing(false);
          return;
        }
        void (async () => {
          await flushDraft();
          onDismiss();
        })();
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [active, approveMemuSummary, flushDraft, isEditing, isMemuAtom, memuEdited, memuPrimaryDisabled, memuSummaryApproved, onDismiss, retired, saveMemuSummary, saveNow, setReaderEditing, showDeleteModal]);

  useEffect(() => {
    if (retired || historical) setShowDeleteModal(false);
  }, [retired, historical]);

  const [revealed, setRevealed] = useState(false);
  useEffect(() => {
    const frame = requestAnimationFrame(() => setRevealed(true));
    return () => cancelAnimationFrame(frame);
  }, []);

  const handleDelete = async () => {
    if (retired || historical || (isMemuMemory && (!active || isDeleting))) return;
    setIsDeleting(true);
    onSavingChange(true);
    setMemuError(null);
    try {
      await onDelete();
      setShowDeleteModal(false);
    } catch (error) {
      if (isStaleSummaryError(error) || isMissingMemoryError(error)) {
        onConflict(!isMissingMemoryError(error));
      } else {
        setMemuError(String(error));
      }
    } finally {
      onSavingChange(false);
      setIsDeleting(false);
    }
  };

  const suggestAtomLinks = useCallback(async (query: string): Promise<AtomLinkSuggestion[]> => {
    const trimmed = query.trim();
    const limit = 12;
    const transport = getTransport();

    const titleMatches = await transport.invoke<AtomLinkSuggestion[]>('get_atom_link_suggestions', {
      q: trimmed,
      limit,
    });
    const titleSuggestions = titleMatches
      .filter((suggestion) => suggestion.id !== atom.id)
      .map((suggestion) => ({
        ...suggestion,
        source: (suggestion.source ?? (trimmed ? 'title' : 'recent')) as AtomLinkSuggestionSource,
      }));

    if (!trimmed || titleSuggestions.length > 0) return titleSuggestions;

    const keywordMatches = await transport.invoke<SemanticSearchResult[]>('search_atoms_keyword', {
      query: trimmed,
      limit,
    });
    const keywordSuggestions = searchResultsToAtomLinkSuggestions(keywordMatches, atom.id, 'content');
    if (keywordSuggestions.length > 0) return keywordSuggestions;

    try {
      const hybridMatches = await transport.invoke<SemanticSearchResult[]>('search_atoms_hybrid', {
        query: trimmed,
        limit,
        threshold: 0.3,
      });
      return searchResultsToAtomLinkSuggestions(hybridMatches, atom.id, 'hybrid');
    } catch (error) {
      console.warn('Atom link hybrid fallback failed:', error);
      return [];
    }
  }, [atom.id]);

  const resolveAtomLink = useCallback(async (id: string) => {
    const linkedAtom = await getTransport().invoke<AtomWithTags | null>('get_atom_by_id', { id });
    if (!linkedAtom) return null;
    return {
      id: linkedAtom.id,
      title: linkedAtom.title,
      snippet: linkedAtom.snippet,
    };
  }, []);

  const atomLinkExtensions = useMemo(
    () => [
      ...atomLinkExtension({
        currentAtomId: atom.id,
        suggestAtoms: suggestAtomLinks,
        resolveAtom: resolveAtomLink,
        openAtom: (id, opts) => onRelatedAtomClick(id, opts),
      }),
      placeholder('Start writing...'),
    ],
    [atom.id, onRelatedAtomClick, resolveAtomLink, suggestAtomLinks],
  );

  return (
    <div
      ref={containerRef}
      tabIndex={-1}
      data-reader-theme={readerTheme}
      onClickCapture={(event) => {
        const target = event.target as HTMLElement;
        if (retired && target.closest('button, a') && !target.closest('[data-dead-tab-action]')) {
          event.preventDefault();
          event.stopPropagation();
        }
      }}
      onSubmitCapture={(event) => {
        if (retired) {
          event.preventDefault();
          event.stopPropagation();
        }
      }}
      className={`h-full flex flex-col bg-[var(--color-bg-main)] transition-opacity duration-300 ease-out focus:outline-none ${
        revealed ? 'opacity-100' : 'opacity-0'
      }`}
    >
      {retired && (
        <div className="z-10 flex flex-wrap items-center justify-between gap-2 border-b border-amber-500/40 bg-amber-500/10 px-4 py-2 text-sm text-amber-500">
          <span>
            {currentAvailable
              ? `This ${isMemuCategory ? 'category' : 'memory'} changed while you were editing. This tab is now a read-only snapshot.`
              : `This ${isMemuCategory ? 'category' : 'memory'} changed while you were editing. This tab is now a read-only snapshot; no current version is available.`}
          </span>
          {currentAvailable && <button type="button" data-dead-tab-action className="rounded border border-amber-500/50 px-3 py-1" onClick={async () => {
            setMemuError(null);
            try {
              await onOpenCurrent();
            } catch (error) {
              setMemuError(String(error));
            }
          }}>Open current version</button>}
        </div>
      )}
      {/* @container makes the two-column layout react to the actual reader
          pane width rather than the viewport. With the chat sidebar open,
          the viewport may be wide while the reader is narrow — without
          container queries the desktop two-column would render at ~600px
          and squeeze the editor. */}
      <div ref={restoreScroll} onScroll={(event) => readerScrollPositions.set(scrollKey, event.currentTarget.scrollTop)} className="@container flex-1 overflow-y-auto scrollbar-auto-hide">
        <div className="max-w-6xl mx-auto px-3 py-5 sm:px-4 sm:py-6 @4xl:px-6 @4xl:flex @4xl:gap-10">
          <div className="flex-1 min-w-0">
            {isMemuAtom ? (
              <div className="space-y-4">
                {isMemuMemory || isMemuCategory ? (
                  <>
                    {historical && <p className="text-sm font-medium text-amber-500">Older version (read-only)</p>}
                    {isMemuMemory && (
                      <div className="flex flex-wrap items-center gap-3 text-xs text-[var(--color-text-secondary)]">
                        {historical ? memoryType : <>
                          <MemoryType value={memoryType} onChange={setMemoryType} disabled={retired || memuStatus !== 'idle'} />
                          <MemoryDay type={atom.source} value={day} onChange={setDay} disabled={retired || memuStatus !== 'idle'} />
                        </>}
                        <MemorySource memory={atom} />
                      </div>
                    )}
                    {isMemuCategory && (
                      <div className="flex flex-wrap items-center gap-2 text-xs text-[var(--color-text-tertiary)]">
                        <span className="rounded-full border border-[var(--color-border)] px-2 py-0.5 capitalize">{atom.category_kind ?? 'topic'}</span>
                        <span>{atom.active === false ? 'Inactive' : 'Active'}</span>
                        {atom.last_evidence_at && <span title={formatDate(atom.last_evidence_at)}>Evidence: {formatDate(atom.last_evidence_at)}</span>}
                        {atom.last_revised_at && <span title={formatDate(atom.last_revised_at)}>Revised: {formatDate(atom.last_revised_at)}</span>}
                      </div>
                    )}
                    {isMemuMemory || memuEditing ? (
                      <div className="space-y-3">
                        {isMemuCategory && (
                          <>
                            <label className="block text-xs text-[var(--color-text-tertiary)]">
                              Type
                              <select value={memuKind} onChange={(e) => setMemuKind(e.target.value as 'lore' | 'topic' | 'goal')} disabled={retired || memuStatus !== 'idle'} className="mt-1 w-full rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-card)] px-3 py-2 text-sm capitalize text-[var(--color-text-primary)] focus:border-[var(--color-accent)] focus:outline-none">
                                <option value="lore">Lore</option>
                                <option value="topic">Topic</option>
                                <option value="goal">Goal</option>
                              </select>
                            </label>
                            <Input value={memuTitle} onChange={(e) => setMemuTitle(e.target.value)} placeholder="Category title" readOnly={retired || memuStatus !== 'idle'} />
                            <textarea
                              value={memuDescription}
                              readOnly={retired || memuStatus !== 'idle'}
                              onChange={(e) => setMemuDescription(e.target.value)}
                              className="min-h-24 w-full resize-y rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-card)] p-3 text-sm leading-6 text-[var(--color-text-primary)] focus:border-[var(--color-accent)] focus:outline-none"
                              placeholder="Description"
                            />
                          </>
                        )}
                        <textarea
                          value={historical ? atom.content : memuSummary}
                          readOnly={retired || historical || memuStatus !== 'idle'}
                          onChange={(e) => setMemuSummary(e.target.value)}
                          className="min-h-[24rem] w-full resize-y rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-card)] p-4 text-sm leading-6 text-[var(--color-text-primary)] focus:border-[var(--color-accent)] focus:outline-none"
                        />
                      </div>
                    ) : (
                      <>
                        <h1 className="text-2xl font-semibold text-[var(--color-text-primary)]">{atom.title}</h1>
                        {atom.description && <p className="text-sm leading-6 text-[var(--color-text-secondary)]">{atom.description}</p>}
                        <div className="prose prose-sm prose-invert max-w-none leading-6 prose-headings:text-[var(--color-text-primary)] prose-p:text-[var(--color-text-primary)] prose-strong:text-[var(--color-text-primary)] prose-li:text-[var(--color-text-primary)]">
                          <DossierMarkdown citations={atom.citations} highlightRef={highlightText}>{atom.content}</DossierMarkdown>
                        </div>
                      </>
                    )}
                    {memuError && (
                      <p className="rounded border border-red-500/40 bg-red-500/10 p-2 text-sm text-red-500">{memuError}</p>
                    )}
                    {isMemuMemory && <MemoryReferences memory={atom} />}
                    {isMemuCategory && memuEditing && <MemoryCitationLinks citations={atom.citations} />}
                    {isMemuCategory && (
                      <DossierMembershipControls
                        atom={atom}
                        disabled={retired}
                        onUpdated={(updated) => onAtomUpdated?.(updated)}
                        onReload={onReload}
                        onOpen={(id) => onRelatedAtomClick(id)}
                      />
                    )}
                    {!historical && <div className="flex flex-wrap gap-2">
                      <button
                        onClick={() => void (memuEdited ? saveMemuSummary() : approveMemuSummary())}
                        disabled={memuPrimaryDisabled}
                        className="rounded bg-[var(--color-accent)] px-3 py-1.5 text-sm text-white transition enabled:hover:brightness-110 enabled:focus-visible:outline enabled:focus-visible:outline-2 enabled:focus-visible:outline-offset-2 enabled:focus-visible:outline-[var(--color-accent)] disabled:cursor-not-allowed disabled:opacity-[0.45]"
                      >
                        {memuPrimaryLabel}
                      </button>
                      {isMemuCategory && (memuEditing ? (
                        <button
                          onClick={() => {
                            setMemuTitle(atom.title);
                            setMemuDescription(atom.description ?? '');
                            setMemuKind(atom.category_kind ?? 'topic');
                            setMemuSummary(atom.content);
                            setMemuEditing(false);
                          }}
                          disabled={retired || memuStatus !== 'idle'}
                          className="rounded border border-[var(--color-border)] px-3 py-1.5 text-sm"
                        >
                          Cancel
                        </button>
                      ) : (
                        <button
                          onClick={() => setMemuEditing(true)}
                          disabled={retired}
                          className="rounded border border-[var(--color-border)] px-3 py-1.5 text-sm"
                        >
                          Edit
                        </button>
                      ))}
                      {isMemuMemory ? (
                        <button
                          onClick={() => setShowDeleteModal(true)}
                          disabled={retired || memuStatus !== 'idle' || memoryIsCited}
                          title={memoryIsCited ? 'Review current dossier citations before deleting' : undefined}
                          className="rounded border border-red-500/50 px-3 py-1.5 text-sm text-red-500 transition-colors enabled:hover:border-red-500 enabled:hover:bg-red-500/10 enabled:focus-visible:outline enabled:focus-visible:outline-2 enabled:focus-visible:outline-offset-2 enabled:focus-visible:outline-red-500 disabled:cursor-not-allowed disabled:opacity-[0.45]"
                        >
                          Delete
                        </button>
                      ) : (
                        <button disabled title="Delete not implemented" className="rounded border border-[var(--color-border)] px-3 py-1.5 text-sm opacity-50">
                          Delete
                        </button>
                      )}
                    </div>}
                  </>
                ) : (
                  <div className="prose prose-invert max-w-none prose-headings:text-[var(--color-text-primary)] prose-p:text-[var(--color-text-primary)] prose-a:text-[var(--color-text-primary)] prose-a:underline prose-a:decoration-[var(--color-border-hover)] prose-strong:text-[var(--color-text-primary)] prose-code:text-[var(--color-accent-light)] prose-code:bg-[var(--color-bg-card)] prose-code:px-1 prose-code:py-0.5 prose-code:rounded prose-pre:bg-[var(--color-bg-card)] prose-pre:border prose-pre:border-[var(--color-border)] prose-blockquote:border-l-[var(--color-accent)] prose-blockquote:text-[var(--color-text-secondary)] prose-li:text-[var(--color-text-primary)]">
                    <DossierMarkdown>{atom.content}</DossierMarkdown>
                  </div>
                )}
              </div>
            ) : (
              <Suspense fallback={null}>
                <AtomicCodeMirrorEditor
                  key={`${atom.id}:${editorRevision}`}
                  documentId={atom.id}
                  markdownSource={editContent}
                  initialRevealText={highlightText}
                  readOnly={!isEditing}
                  blurEditorOnMount={!isEditing}
                  onMarkdownChange={setEditContent}
                  onLinkClick={(url) => {
                    void openExternalUrl(url);
                  }}
                  editorHandleRef={editorHandleRef}
                  extensions={atomLinkExtensions}
                />
              </Suspense>
            )}
          </div>

          <div className="w-full @4xl:w-80 @4xl:shrink-0 mt-6 @4xl:mt-0 border border-[var(--color-border)] rounded-lg p-4 self-start">
            {!historical && <div className="mb-4">
              {/* Source URL + delete share a row — delete sits to the right
                  of the input. */}
              <div className="flex items-center gap-1.5">
                <div className="flex-1 min-w-0">
                  <Input
                    value={editSourceUrl}
                    onChange={(e) => setEditSourceUrl(e.target.value)}
                    placeholder="Source URL (optional)"
                    className="text-xs"
                    disabled={isMemuAtom}
                  />
                </div>
                <button
                  onClick={() => setShowDeleteModal(true)}
                  disabled={isMemuAtom}
                  className="shrink-0 p-1.5 rounded text-[var(--color-text-secondary)] hover:text-red-400 hover:bg-[var(--color-bg-hover)] transition-colors"
                  title="Delete atom"
                  aria-label="Delete atom"
                >
                  <Trash2 className="w-3.5 h-3.5" strokeWidth={2} />
                </button>
              </div>
              {atom.source_url && (
                <button
                  type="button"
                  onClick={() => {
                    void openExternalUrl(atom.source_url!);
                  }}
                  className="mt-2 inline-block text-xs text-[var(--color-text-tertiary)] hover:text-[var(--color-accent)]"
                >
                  Open source
                </button>
              )}
            </div>}

            <div className="mb-4">
              <div className="flex flex-wrap gap-1.5 mb-2">
                {editTags.map((tag) => (
                  <TagChip
                    key={tag.id}
                    name={tag.name}
                    size="sm"
                    onRemove={isMemuAtom ? undefined : () => setEditTags(editTags.filter((t) => t.id !== tag.id))}
                    onClick={() => onTagClick(tag.id)}
                  />
                ))}
                {!isMemuAtom && <button
                  onClick={() => setShowTagSelector(!showTagSelector)}
                  className="text-xs text-[var(--color-accent)] hover:text-[var(--color-accent-light)] transition-colors px-1.5 py-0.5 rounded border border-dashed border-[var(--color-border)]"
                >
                  +
                </button>}
              </div>
              {!isMemuAtom && showTagSelector && (
                <TagSelector selectedTags={editTags} onTagsChange={setEditTags} />
              )}
            </div>

            {!isMemuAtom && editTags.length === 0 && (
              <div className="mb-4 rounded-xl border border-dashed border-[var(--color-border)] bg-[var(--color-bg-card)]/60 p-3">
                <div className="flex items-center justify-between gap-3">
                  <div className="min-w-0">
                    <p className="text-sm text-[var(--color-text-primary)]">No tags yet</p>
                    <p className="mt-1 text-xs text-[var(--color-text-tertiary)]">
                      Run tagging for this atom manually.
                    </p>
                  </div>
                  <button
                    onClick={() => {
                      void handleAutoTag();
                    }}
                    disabled={isTaggingInFlight}
                    className="shrink-0 rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-elevated)] px-3 py-1.5 text-xs font-medium text-[var(--color-text-primary)] transition-colors hover:border-[var(--color-accent)] hover:text-[var(--color-accent)] disabled:cursor-not-allowed disabled:opacity-60"
                  >
                    {isTaggingInFlight ? 'Tagging...' : 'Auto-tag'}
                  </button>
                </div>
              </div>
            )}

            {isMemuMemory && !historical && (
              <MemoryEntityControls
                memoryId={atom.id}
                active={active && !retired}
                readOnly={retired || memuStatus !== 'idle'}
                entityIds={atom.entity_ids}
                entityNames={atom.entity_names}
                onUpdated={updated => {
                  useCanvasStore.getState().invalidateCanvasData();
                  onAtomUpdated?.(updated);
                }}
              />
            )}

            {/* Dates */}
            <div className="text-xs text-[var(--color-text-tertiary)] space-y-0.5">
              {historical && savedDay && <p>{savedDay}</p>}
              {!isMemuMemory && atom.published_at && <p>{formatDate(atom.published_at)}</p>}
              <p>{formatDate(atom.updated_at)}</p>
            </div>

            {/* Neighborhood graph — always visible */}
            {atom.embedding_status !== 'failed' && (
              <div className="mt-4">
                <MiniGraphPreview atomId={atom.id} onExpand={onViewGraph} />
              </div>
            )}

            {/* Related atoms — collapsible */}
            {atom.embedding_status !== 'failed' && (
              <SidebarRelatedAtoms atomId={atom.id} onAtomClick={onRelatedAtomClick} />
            )}
          </div>
        </div>
      </div>

      {/* Delete Confirmation Modal */}
      <Modal
        isOpen={showDeleteModal && !retired && !historical && (!isMemuMemory || active)}
        onClose={() => {
          setShowDeleteModal(false);
          setMemuError(null);
        }}
        title={isMemuMemory ? 'Delete Memory' : 'Delete Atom'}
        confirmLabel={isDeleting ? 'Deleting...' : 'Delete'}
        confirmDisabled={isMemuMemory && isDeleting}
        confirmVariant="danger"
        onConfirm={handleDelete}
      >
        <p>Are you sure you want to delete this {isMemuMemory ? 'memory' : 'atom'}? This action cannot be undone.</p>
        {memuError && (
          <p className="mt-3 rounded border border-red-500/40 bg-red-500/10 p-2 text-sm text-red-500">{memuError}</p>
        )}
      </Modal>
    </div>
  );
}

function isTypingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable;
}

function searchResultsToAtomLinkSuggestions(
  results: SemanticSearchResult[],
  currentAtomId: string,
  source: AtomLinkSuggestionSource,
): AtomLinkSuggestion[] {
  return results
    .filter((result) => result.id !== currentAtomId)
    .map((result) => ({
      id: result.id,
      title: result.title,
      snippet: result.matching_chunk_content || result.snippet,
      source,
    }));
}

function SidebarRelatedAtoms({ atomId, onAtomClick }: { atomId: string; onAtomClick: (id: string, opts?: { newTab?: boolean }) => void }) {
  const [relatedAtoms, setRelatedAtoms] = useState<SimilarAtomResult[]>([]);
  const [isCollapsed, setIsCollapsed] = useState(true);
  const [hasLoaded, setHasLoaded] = useState(false);
  const [isLoading, setIsLoading] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setRelatedAtoms([]);
    setHasLoaded(false);
    setIsLoading(true);
    findSimilarAtoms(atomId, 5, 0.6)
      .then((results) => {
        if (cancelled) return;
        setRelatedAtoms(results);
        setHasLoaded(true);
      })
      .catch((error) => {
        if (cancelled) return;
        console.error(error);
        setRelatedAtoms([]);
        setHasLoaded(true);
      })
      .finally(() => {
        if (!cancelled) setIsLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [atomId]);

  return (
    <div className="mt-4">
      <button
        onClick={() => setIsCollapsed(!isCollapsed)}
        className="flex items-center justify-between w-full text-xs font-medium text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)] transition-colors"
      >
        <span>{atomId.startsWith('memory:') ? 'Similar memories' : 'Related atoms'}</span>
        <ChevronDown className={`w-3 h-3 transition-transform ${isCollapsed ? '' : 'rotate-180'}`} strokeWidth={2} />
      </button>
      {!isCollapsed && (
        <div className="mt-2 space-y-1.5">
          {isLoading ? (
            <div className="text-xs text-[var(--color-text-tertiary)]">Loading...</div>
          ) : relatedAtoms.length > 0 ? (
            relatedAtoms.map((result) => (
              <button
                key={result.id}
                onClick={(e) => onAtomClick(result.id, { newTab: e.metaKey || e.ctrlKey })}
                onAuxClick={(e) => {
                  if (e.button === 1) {
                    e.preventDefault();
                    onAtomClick(result.id, { newTab: true });
                  }
                }}
                className="w-full text-left p-2 rounded-md hover:bg-[var(--color-bg-hover)] transition-colors"
              >
                <p className="text-xs text-[var(--color-text-primary)] line-clamp-2">
                  {result.title || 'Untitled'}
                </p>
                <span className="text-[10px] text-[var(--color-accent)]">
                  {Math.round(result.similarity_score * 100)}% similar
                </span>
              </button>
            ))
          ) : hasLoaded ? (
            <div className="text-xs text-[var(--color-text-tertiary)]">No similar atoms found</div>
          ) : null}
        </div>
      )}
    </div>
  );
}
