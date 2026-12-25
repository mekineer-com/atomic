import { useCallback, useEffect, useLayoutEffect, useRef, useState, type FocusEvent } from 'react';
import { FoldVertical, UnfoldVertical } from 'lucide-react';
import { getTransport } from '../../lib/transport';
import type { AtomWithTags, DossierChangeDetail, DossierChangeEvent, DossierUsage, MemoryCitation } from '../../stores/atoms';
import { matchesMemoryScope, reconcileMemoryCreation, type MemoryCreatedEvent } from '../../stores/atoms';
import { formatDate } from '../../lib/date';
import { MemoryReferences, MemoryCitationLinks } from './DossierMarkdown';
import { MemoryDay, MemorySource, MemoryType } from './MemoryDay';

type MemoryReview = {
  id: string;
  memory_ref?: number | null;
  summary: string;
  previous_summary?: string;
  memory_type: string;
  source_role?: string | null;
  speaker_label?: string | null;
  happened_at?: string | null;
  dossier_usages?: DossierUsage[];
  related_memories?: AtomWithTags['related_memories'];
  similar_to?: string[];
  similarity?: number;
};

function memoryReview(atom: AtomWithTags): MemoryReview {
  return {
    id: atom.id, summary: atom.content, memory_type: atom.source ?? '', memory_ref: atom.memory_ref,
    source_role: atom.source_role, speaker_label: atom.speaker_label,
    happened_at: atom.published_at, dossier_usages: atom.dossier_usages,
    related_memories: atom.related_memories,
  };
}

const CLUSTER_COLORS = [
  { bar: '#f59e0b', badgeBg: 'rgba(245, 158, 11, 0.2)', badgeText: '#fcd34d' },
  { bar: '#0ea5e9', badgeBg: 'rgba(14, 165, 233, 0.2)', badgeText: '#7dd3fc' },
];

/** Assign each clustered item a color index once per fetch; removals never re-deal colors. */
function assignClusterColors(items: MemoryReview[]): Record<string, number> {
  const colorByKey: Record<string, number> = {};
  const colorByItem: Record<string, number> = {};
  let next = 0;
  for (const item of items) {
    if (!item.similar_to?.length) continue;
    const clusterKey = [item.id, ...item.similar_to].sort()[0];
    if (!(clusterKey in colorByKey)) colorByKey[clusterKey] = next++ % CLUSTER_COLORS.length;
    colorByItem[item.id] = colorByKey[clusterKey];
  }
  return colorByItem;
}

type CategoryReview = {
  id: string;
  summary: string;
  approved_summary?: string | null;
  previous_summary?: string | null;
  label?: string;
  description?: string | null;
  approved_description?: string | null;
  category_kind?: 'lore' | 'topic' | 'goal' | null;
  active?: boolean;
  last_evidence_at?: string | null;
  last_revised_at?: string | null;
  citations?: MemoryCitation[];
};

type SoulSummaryReview = CategoryReview & {
  kind: string;
};

type SummaryMutationResponse = CategoryReview & {
  kind?: string;
  pending?: boolean;
  summaries_revision: number;
};

function sameEditableCategory(a: CategoryReview, b: CategoryReview) {
  return a.summary === b.summary && (a.label ?? '') === (b.label ?? '')
    && (a.description ?? '') === (b.description ?? '');
}

function patchDossierUsage(item: MemoryReview, category: DossierChangeDetail): MemoryReview {
  const member = category.members.find(member => member.id === item.id);
  const citation = category.citations.find(citation => `memory:${citation.memory_id}` === item.id);
  const usages = item.dossier_usages ?? [];
  if (!member && !citation && !usages.some(usage => usage.id === category.id)) return item;
  const dossier_usages = usages.filter(usage => usage.id !== category.id);
  if (member || citation) dossier_usages.push({
    id: category.id, name: category.label ?? category.id,
    cited: Boolean(citation), ref: citation?.ref ?? member?.memory_ref,
  });
  dossier_usages.sort((a, b) => a.name.localeCompare(b.name));
  return { ...item, dossier_usages };
}

type PendingReviews = {
  items: MemoryReview[];
  categories: CategoryReview[];
  soul_summaries: SoulSummaryReview[];
  summaries_revision: number;
  recent_removals?: { memory_id: string; memory_ref: number | null }[];
};

type SummaryScrollPosition = { approved: number; draft: number };

function fitSummary(...fields: HTMLTextAreaElement[]) {
  for (const field of fields) field.style.height = '0';
  const height = Math.max(...fields.map(field => field.scrollHeight + field.offsetHeight - field.clientHeight));
  for (const field of fields) field.style.height = `${height}px`;
}

function collapseComparisons(event: FocusEvent<HTMLElement>) {
  if (event.currentTarget.contains(event.relatedTarget as Node | null)) return;
  event.currentTarget.querySelectorAll<HTMLTextAreaElement>('[data-summary-comparison]').forEach((field) => { field.style.height = ''; });
}

function ComparisonField({ label, value, scrollPosition, sizeClass, autoFit = true, disabled, onChange }: {
  label: string;
  value: string;
  scrollPosition: SummaryScrollPosition;
  sizeClass: string;
  autoFit?: boolean;
  disabled?: boolean;
  onChange?: (text: string) => void;
}) {
  const side = onChange ? 'draft' : 'approved';
  return <textarea aria-label={label} data-summary-comparison readOnly={!onChange || disabled}
    ref={(node) => { if (node) node.scrollTop = scrollPosition[side]; }}
    onFocus={autoFit ? (event) => fitSummary(event.currentTarget) : undefined}
    onInput={autoFit && onChange ? (event) => fitSummary(event.currentTarget) : undefined}
    onScroll={(event) => { scrollPosition[side] = event.currentTarget.scrollTop; }}
    className={`${sizeClass} overflow-y-scroll rounded border border-[var(--color-border)] bg-transparent p-2 font-sans text-sm leading-5 tracking-normal [scrollbar-gutter:stable] focus:overflow-y-auto ${onChange ? '' : 'text-[var(--color-text-secondary)]'}`}
    value={value} onChange={(event) => onChange?.(event.target.value)} />;
}

export function PendingReviewPanel({ onStale, active = true }: { onStale?: () => void; active?: boolean } = {}) {
  const [reviews, setReviews] = useState<PendingReviews>({ items: [], categories: [], soul_summaries: [], summaries_revision: 0 });
  const [clusterColors, setClusterColors] = useState<Record<string, number>>({});
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [summariesStale, setSummariesStale] = useState(false);
  const [summaryBusy, setSummaryBusy] = useState(false);
  const [hasDirtyReviews, setHasDirtyReviews] = useState(false);
  const [needsFullRead, setNeedsFullRead] = useState(true);
  const [needsReferenceRead, setNeedsReferenceRead] = useState(false);
  const [readingReferences, setReadingReferences] = useState(false);
  const busyReviews = useRef(new Map<string, boolean>());
  const dirtyReviews = useRef(new Set<string>());
  const summariesRevision = useRef(0);
  const snapshotRevision = useRef(-1);
  const reviewRevisions = useRef(new Map<string, number>());
  const displayedCategories = useRef(reviews.categories);
  displayedCategories.current = reviews.categories;
  const reviewEvents = useRef(0);
  const stale = useRef(false);
  const activeRef = useRef(active);
  activeRef.current = active;
  const summaryScrollPositions = useRef(new Map<string, SummaryScrollPosition>());
  const onStaleRef = useRef(onStale);
  onStaleRef.current = onStale;
  const markStale = useCallback(() => {
    stale.current = true;
    setSummariesStale(true);
    onStaleRef.current?.();
  }, []);
  const changeSummaryBusy = useCallback((busy: boolean, reviewKey: string, deleting = false) => {
    if (busy) busyReviews.current.set(reviewKey, deleting);
    else busyReviews.current.delete(reviewKey);
    setSummaryBusy(busyReviews.current.size > 0);
  }, []);
  const changeSummaryDirty = useCallback((reviewKey: string, dirty: boolean) => {
    if (dirty) dirtyReviews.current.add(reviewKey);
    else dirtyReviews.current.delete(reviewKey);
    setHasDirtyReviews(dirtyReviews.current.size > 0);
  }, []);
  const scrollPosition = useCallback((id: string) => {
    let position = summaryScrollPositions.current.get(id);
    if (!position) {
      position = { approved: 0, draft: 0 };
      summaryScrollPositions.current.set(id, position);
    }
    return position;
  }, []);

  const loadReviews = useCallback(async (referencesOnly = false) => {
    if (referencesOnly) setReadingReferences(true);
    else {
      setLoading(true);
      setError(null);
    }
    try {
      for (let attempt = 0; attempt < 2; attempt += 1) {
        const eventVersion = reviewEvents.current;
        const fetched = await getTransport().invoke<PendingReviews>('list_pending_memu_reviews');
        if (stale.current) return;
        if (eventVersion !== reviewEvents.current || fetched.summaries_revision < summariesRevision.current) {
          if (referencesOnly) {
            setNeedsReferenceRead(true);
            return;
          }
          if (!activeRef.current) {
            setNeedsFullRead(true);
            return;
          }
          if (attempt === 0) continue;
          setError('Reviews changed while loading. Refresh to try again.');
          setLoadFailed(true);
          return;
        }
        if (referencesOnly) {
          // Refresh references and receipts without replacing draft baselines.
          setNeedsReferenceRead(false);
          const byId = new Map(fetched.categories.map(category => [category.id, category]));
          const memories = new Map(fetched.items.map(item => [item.id, item]));
          setReviews(current => ({
            ...current,
            recent_removals: fetched.recent_removals,
            items: current.items.map(item => ({ ...item, related_memories: memories.get(item.id)?.related_memories })),
            categories: current.categories.map(category => {
              const latest = byId.get(category.id);
              return latest && latest.summary === category.summary
                ? { ...category, citations: latest.citations } : category;
            }),
          }));
          return;
        }
        summariesRevision.current = fetched.summaries_revision;
        snapshotRevision.current = fetched.summaries_revision;
        reviewRevisions.current.clear();
        setReviews(fetched);
        setClusterColors(assignClusterColors(fetched.items));
        break;
      }
      setLoadFailed(false);
      setSummariesStale(false);
    } catch (err) {
      setError(String(err));
      if (!referencesOnly) setLoadFailed(true);
    } finally {
      if (referencesOnly) setReadingReferences(false);
      else setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!active || stale.current || loading || readingReferences) return;
    if (needsFullRead && dirtyReviews.current.size === 0 && busyReviews.current.size === 0) {
      setNeedsFullRead(false);
      setNeedsReferenceRead(false);
      void loadReviews();
    } else if (needsReferenceRead) {
      setNeedsReferenceRead(false);
      void loadReviews(true);
    }
  }, [active, hasDirtyReviews, loading, loadReviews, needsReferenceRead, needsFullRead, readingReferences, summaryBusy]);

  useEffect(() => getTransport().subscribe<DossierChangeEvent>('memu-reviews-changed', (change) => {
    if (stale.current) return;
    const { category, category_id, memory_id, pending, summaries_revision } = change;
    const reviewKey = `category:${category_id}`;
    const lastRevision = reviewRevisions.current.get(reviewKey) ?? snapshotRevision.current;
    if (summaries_revision <= lastRevision) return;
    reviewEvents.current += 1;
    const dirty = dirtyReviews.current.has(reviewKey);
    const displayed = displayedCategories.current.find(row => row.id === category_id);
    if (category && dirty && !busyReviews.current.has(reviewKey)
      && displayed && (!pending || !sameEditableCategory(displayed, category))) {
      markStale();
      return;
    }
    if (category) reviewRevisions.current.set(reviewKey, summaries_revision);
    summariesRevision.current = Math.max(summariesRevision.current, summaries_revision);
    if (!category) {
      setNeedsFullRead(true);
      setReviews(current => ({
        ...current,
        summaries_revision: Math.max(current.summaries_revision, summaries_revision),
        categories: pending || dirty || memory_id ? current.categories : current.categories.filter(row => row.id !== category_id),
      }));
      return;
    }
    setReviews(current => ({
      ...current,
      summaries_revision: Math.max(current.summaries_revision, summaries_revision),
      items: current.items.map(item => patchDossierUsage(item, category)),
      // A dirty row with a save in flight is removed only by a successful response.
      categories: !pending
        ? current.categories.filter(row => dirty || row.id !== category_id)
        : current.categories.some(row => row.id === category_id)
          ? current.categories.map(row => row.id === category_id ? category : row)
          : [...current.categories, category],
    }));
  }), [markStale]);

  useEffect(() => getTransport().subscribe<SummaryMutationResponse>('memu-soul-summary-changed', (change) => {
    if (stale.current) return;
    reviewEvents.current += 1;
    if (!Number.isFinite(change.summaries_revision)) {
      if (dirtyReviews.current.size > 0) {
        markStale();
        return;
      }
      setNeedsFullRead(true);
      return;
    }
    if (!change.kind) return;
    const reviewKey = `soul:${change.kind}`;
    const lastRevision = reviewRevisions.current.get(reviewKey) ?? snapshotRevision.current;
    if (change.summaries_revision <= lastRevision) return;
    if (dirtyReviews.current.has(reviewKey) && !busyReviews.current.has(reviewKey)) {
      markStale();
      return;
    }
    reviewRevisions.current.set(reviewKey, change.summaries_revision);
    summariesRevision.current = Math.max(summariesRevision.current, change.summaries_revision);
    setReviews((current) => ({
      ...current,
      summaries_revision: Math.max(current.summaries_revision, change.summaries_revision),
      soul_summaries: change.pending === false
        ? current.soul_summaries.filter((row) => row.kind !== change.kind)
        : current.soul_summaries.map((row) => row.kind === change.kind ? { ...row, ...change } : row),
    }));
  }), [markStale]);

  useEffect(() => {
    let disposed = false;
    const unsubscribe = getTransport().subscribe<MemoryCreatedEvent>('memu-memory-created', change => {
      const stillCurrent = () => !disposed && !stale.current && matchesMemoryScope(change);
      if (!stillCurrent() || change.atom.approved_at !== null) return;
      reviewEvents.current += 1;
      void reconcileMemoryCreation(change, stillCurrent, atom => {
        if (atom.approved_at !== null) return;
        setReviews(current => current.items.some(item => item.id === atom.id) ? current : {
          ...current, items: [...current.items, memoryReview(atom)],
        });
      }, () => reviewEvents.current).catch(err => {
        if (stillCurrent()) setError(String(err));
      });
    });
    return () => { disposed = true; unsubscribe(); };
  }, []);

  useEffect(() => getTransport().subscribe<AtomWithTags & { previous_summary?: string; mentions_only?: boolean }>('atom-updated', (atom) => {
    if (stale.current || atom.mentions_only === true || !atom.id.startsWith('memory:')) return;
    reviewEvents.current += 1;
    const id = atom.id;
    const busy = busyReviews.current.has(id);
    if (dirtyReviews.current.has(id) && !busy) {
      markStale();
      return;
    }
    setReviews((current) => {
      const categories = current.categories.map(category => category.citations?.some(citation => `memory:${citation.memory_id}` === id)
        ? { ...category, citations: category.citations.map(citation => `memory:${citation.memory_id}` === id
          ? { ...citation, summary: atom.content } : citation) }
        : category);
      const items = current.items.map(item => item.related_memories?.some(link => link.id === id)
        ? { ...item, related_memories: item.related_memories.map(link => link.id === id
          ? { ...link, summary: atom.content } : link) }
        : item);
      if (busy && atom.previous_summary === undefined) return { ...current, categories, items };
      if (atom.approved_at) return { ...current, categories, items: items.filter((item) => item.id !== id) };
      const edited = atom.previous_summary === undefined ? null : {
        ...memoryReview(atom), previous_summary: atom.previous_summary,
      };
      if (edited && !items.some(item => item.id === id)) {
        return { ...current, categories, items: [...items, edited] };
      }
      return { ...current, categories, items: items.map(item => item.id === id
        ? { ...item, summary: atom.content, memory_type: atom.source ?? item.memory_type, happened_at: atom.published_at,
          source_role: atom.source_role, speaker_label: atom.speaker_label, ...edited,
          related_memories: atom.related_memories ?? item.related_memories } : item) };
    });
  }), [markStale]);

  useEffect(() => getTransport().subscribe('memu-memory-link-changed', (change: { user_id: string; soul_id: string }) => {
    if (stale.current || !matchesMemoryScope(change)) return;
    reviewEvents.current += 1;
    setNeedsReferenceRead(true);
  }), []);

  useEffect(() => getTransport().subscribe<{ id: string; by_agent?: boolean }>('memu-memory-deleted', ({ id, by_agent }) => {
    if (stale.current) return;
    reviewEvents.current += 1;
    const ownDelete = busyReviews.current.get(id) === true;
    if (dirtyReviews.current.has(id) && !ownDelete) {
      markStale();
      return;
    }
    setReviews((current) => ({
      ...current,
      items: current.items.filter(item => item.id !== id).map(item => ({
        ...item, related_memories: item.related_memories?.filter(link => link.id !== id),
      })),
      categories: current.categories.map(category => category.citations?.some(citation => `memory:${citation.memory_id}` === id)
        ? { ...category, citations: category.citations.filter(citation => `memory:${citation.memory_id}` !== id) }
        : category),
    }));
    if (by_agent) setNeedsReferenceRead(true);
  }), [markStale]);

  const acceptRevision = (revision: number) => {
    if (Number.isFinite(revision)) summariesRevision.current = Math.max(summariesRevision.current, revision);
  };
  const summaryActionsDisabled = loading || loadFailed || summariesStale || summaryBusy;
  // Remove the acted-on row in place (no refetch: reordering would scatter its cluster
  // mates). Survivors keep their badge/color even when the last cluster mate goes —
  // consistent visuals beat live-updating cluster membership mid-review.
  const removeMemory = (actedOn: MemoryReview) => {
    if (stale.current) return;
    reviewEvents.current += 1;
    setReviews((r) => ({ ...r, items: r.items.filter(item => item.id !== actedOn.id
      || item.summary !== actedOn.summary || item.previous_summary !== actedOn.previous_summary) }));
  };
  const reportError = (err: unknown) => setError(String(err));

  return (
    <div className="h-full overflow-y-auto bg-[var(--color-bg-main)] p-4">
        <div className="mb-4 flex items-start justify-between gap-3">
          <div>
            <h2 className="text-lg font-semibold text-[var(--color-text-primary)]">memU review</h2>
            <p className="text-sm text-[var(--color-text-secondary)]">Approve agent edits and pending memories.</p>
          </div>
          {!summariesStale && <button type="button" disabled={loading || readingReferences || hasDirtyReviews || summaryBusy} title={hasDirtyReviews ? 'Save or discard edits before refreshing' : undefined} onClick={() => void loadReviews()} className="rounded border border-[var(--color-border)] px-3 py-1.5 text-sm disabled:opacity-50">Refresh</button>}
        </div>

        {loading && <p className="text-sm text-[var(--color-text-secondary)]">Loading...</p>}
        {error && <p className="mb-3 rounded border border-red-500/40 bg-red-500/10 p-2 text-sm text-red-500">{error}</p>}
        {summariesStale && <p className="sticky top-0 z-20 mb-3 rounded border border-amber-500/40 bg-[var(--color-bg-main)] p-2 text-sm text-amber-500">Memory summaries changed. This tab is now a read-only snapshot. Open Approvals again to see the latest.</p>}
        {!loading && reviews.items.length === 0 && reviews.categories.length === 0 && reviews.soul_summaries.length === 0 && (
          <p className="text-sm text-[var(--color-text-secondary)]">Nothing pending.</p>
        )}

        <div
          className="grid gap-4 lg:grid-cols-[2fr_3fr]"
          onClickCapture={summariesStale ? (event) => {
            if ((event.target as HTMLElement).closest('button:not([data-dossier-toggle]), a')) {
              event.preventDefault();
              event.stopPropagation();
            }
          } : undefined}
        >
          <section className="space-y-3">
            <h3 className="font-medium text-[var(--color-text-primary)]">Memories</h3>
            {!!reviews.recent_removals?.length && (
              <details className="rounded border border-[var(--color-border)] p-3 text-sm">
                <summary>Recently removed by your Soul ({reviews.recent_removals.length}; latest 100)</summary>
                <p className="mt-2 break-words text-[var(--color-text-secondary)]">
                  {reviews.recent_removals.map(({ memory_id, memory_ref }) => memory_ref == null ? memory_id : `[M${memory_ref}]`).join(', ')}
                </p>
              </details>
            )}
            {reviews.items.map((item) => (
              <MemoryRow
                key={item.id}
                item={item}
                scrollPosition={scrollPosition(item.id)}
                accentClass={item.similar_to?.length && clusterColors[item.id] != null ? CLUSTER_COLORS[clusterColors[item.id]] : null}
                disabled={summariesStale || loading}
                onStale={markStale}
                onDirtyChange={changeSummaryDirty}
                onBusyChange={changeSummaryBusy}
                onDone={() => removeMemory(item)}
                onError={reportError}
              />
            ))}
          </section>

          <section className="space-y-3">
            <h3 className="font-medium text-[var(--color-text-primary)]">Categories</h3>
            {reviews.categories.map((category) => (
              <GeneratedSummaryRow
                key={category.id}
                review={category}
                kind="category"
                revision={reviews.summaries_revision}
                scrollPosition={scrollPosition(category.id)}
                disabled={summaryActionsDisabled}
                onStale={markStale}
                onDirtyChange={changeSummaryDirty}
                onBusyChange={changeSummaryBusy}
                onDone={(result) => {
                  if (stale.current) return;
                  acceptRevision(result.summaries_revision);
                  setReviews(r => ({
                    ...r,
                    categories: r.categories.filter(row => row.id !== category.id || !sameEditableCategory(row, category)),
                    summaries_revision: Math.max(r.summaries_revision, result.summaries_revision),
                  }));
                }}
                onError={reportError}
              />
            ))}
            {reviews.soul_summaries.map((summary) => (
              <GeneratedSummaryRow
                key={summary.id}
                review={summary}
                kind="soul"
                revision={reviews.summaries_revision}
                scrollPosition={scrollPosition(summary.id)}
                disabled={summaryActionsDisabled}
                onStale={markStale}
                onDirtyChange={changeSummaryDirty}
                onBusyChange={changeSummaryBusy}
                onDone={(result) => {
                  if (stale.current) return;
                  acceptRevision(result.summaries_revision);
                  setReviews((r) => ({
                    ...r,
                    summaries_revision: Number.isFinite(result.summaries_revision)
                      ? Math.max(r.summaries_revision, result.summaries_revision)
                      : r.summaries_revision,
                    soul_summaries: r.soul_summaries.filter((row) => row.kind !== summary.kind),
                  }));
                }}
                onError={reportError}
              />
            ))}
          </section>
        </div>
    </div>
  );
}

function MemoryRow({
  item,
  scrollPosition,
  accentClass,
  disabled,
  onStale,
  onDirtyChange,
  onBusyChange,
  onDone,
  onError,
}: {
  item: MemoryReview;
  scrollPosition: SummaryScrollPosition;
  accentClass: (typeof CLUSTER_COLORS)[number] | null;
  disabled: boolean;
  onStale: () => void;
  onDirtyChange: (id: string, dirty: boolean) => void;
  onBusyChange: (busy: boolean, reviewKey: string, deleting?: boolean) => void;
  onDone: () => void;
  onError: (err: unknown) => void;
}) {
  const [summary, setSummary] = useState(item.summary);
  const [busy, setBusy] = useState(false);
  const savedDay = item.happened_at?.slice(0, 10) ?? '';
  const [day, setDay] = useState(savedDay);
  const [type, setType] = useState(item.memory_type);
  const edited = summary !== item.summary || day !== savedDay || type !== item.memory_type;
  const cited = item.dossier_usages?.some(usage => usage.cited) ?? false;
  const reviewKey = item.id;
  useEffect(() => setSummary(item.summary), [item.summary]);
  useEffect(() => setDay(savedDay), [savedDay]);
  useEffect(() => setType(item.memory_type), [item.memory_type]);
  useEffect(() => {
    onDirtyChange(reviewKey, edited);
    return () => onDirtyChange(reviewKey, false);
  }, [edited, onDirtyChange, reviewKey]);
  const run = async (fn: () => Promise<unknown>, deleting = false) => {
    setBusy(true);
    onBusyChange(true, reviewKey, deleting);
    try {
      await fn();
      onDone();
    } catch (err) {
      if (String(err).includes('summary_snapshot_stale')) onStale();
      else onError(err);
    } finally {
      onBusyChange(false, reviewKey);
      setBusy(false);
    }
  };

  return (
    <article
      onBlur={collapseComparisons}
      className="rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-card)] p-3"
      style={accentClass ? { borderLeft: `4px solid ${accentClass.bar}` } : undefined}
    >
      <div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-[var(--color-text-tertiary)]">
        <MemoryType value={type} onChange={setType} disabled={disabled || busy} />
        <MemoryDay type={item.memory_type} value={day} onChange={setDay} disabled={disabled || busy} />
        <MemorySource memory={item} />
        {item.similarity != null && (
          <span
            className="rounded-full px-2 py-0.5 font-medium"
            style={accentClass ? { backgroundColor: accentClass.badgeBg, color: accentClass.badgeText } : undefined}
          >
            ≈ {Math.round(item.similarity * 100)}%
          </span>
        )}
      </div>
      <div className={item.previous_summary !== undefined ? 'grid gap-2 lg:grid-cols-2' : ''}>
        {item.previous_summary !== undefined && (
          <label className="block text-sm lg:contents">
            <span className="lg:row-start-1">Before last edit</span>
            <ComparisonField sizeClass="block min-h-28 w-full" label="Before last edit" value={item.previous_summary} scrollPosition={scrollPosition} />
          </label>
        )}
        <label className="block text-sm lg:contents">
          {item.previous_summary !== undefined && <span className="lg:row-start-1">After</span>}
          <ComparisonField sizeClass="block min-h-28 w-full" label={item.previous_summary === undefined ? 'Memory summary' : 'After'} value={summary} scrollPosition={scrollPosition} disabled={disabled || busy} onChange={setSummary} />
        </label>
      </div>
      <MemoryReferences memory={item} />
      <div className="mt-2 flex gap-2">
        <button disabled={busy || disabled} className="rounded bg-[var(--color-accent)] px-3 py-1 text-sm text-white transition enabled:hover:brightness-110 enabled:focus-visible:outline enabled:focus-visible:outline-2 enabled:focus-visible:outline-offset-2 enabled:focus-visible:outline-[var(--color-accent)] disabled:cursor-not-allowed disabled:opacity-[0.45]" onClick={() => run(() => getTransport().invoke(edited ? 'update_memory_summary' : 'approve_memory', {
          id: item.id, displayed_summary: item.summary,
          ...(summary !== item.summary ? { summary } : {}),
          ...(day !== savedDay ? { day: day || null } : {}),
          ...(type !== item.memory_type ? { memory_type: type } : {}),
        }))}>{edited ? 'Save + approve' : 'Approve'}</button>
        <button disabled={busy || disabled || cited} title={cited ? 'Review current dossier citations before deleting' : undefined} className="rounded border border-red-500/50 px-3 py-1 text-sm text-red-500 transition-colors enabled:hover:border-red-500 enabled:hover:bg-red-500/10 enabled:focus-visible:outline enabled:focus-visible:outline-2 enabled:focus-visible:outline-offset-2 enabled:focus-visible:outline-red-500 disabled:cursor-not-allowed disabled:opacity-[0.45]" onClick={() => run(() => getTransport().invoke('delete_memory', { id: item.id, displayed_summary: item.summary }), true)}>Delete</button>
      </div>
    </article>
  );
}

function GeneratedSummaryRow({
  review,
  kind,
  revision,
  scrollPosition,
  disabled,
  onStale,
  onDirtyChange,
  onBusyChange,
  onDone,
  onError,
}: {
  review: CategoryReview | SoulSummaryReview;
  kind: 'category' | 'soul';
  revision: number;
  scrollPosition: SummaryScrollPosition;
  disabled: boolean;
  onStale: () => void;
  onDirtyChange: (id: string, dirty: boolean) => void;
  onBusyChange: (busy: boolean, reviewKey: string) => void;
  onDone: (result: SummaryMutationResponse) => void;
  onError: (err: unknown) => void;
}) {
  const [summary, setSummary] = useState(review.summary);
  const [title, setTitle] = useState(review.label ?? '');
  const [description, setDescription] = useState(review.description ?? '');
  const [busy, setBusy] = useState(false);
  const previousUnapproved = kind === 'category' && review.approved_summary == null ? review.previous_summary : null;
  const before = review.approved_summary ?? previousUnapproved ?? '';
  const sizeClass = kind === 'category' ? 'min-h-[130px]' : 'min-h-[21rem]';
  const [expanded, setExpanded] = useState(false);
  const comparison = useRef<HTMLDivElement>(null);
  const toggleLabel = expanded ? 'Collapse dossier' : 'Expand dossier';
  useLayoutEffect(() => {
    if (!expanded) return;
    const fields = [...comparison.current!.querySelectorAll('textarea')];
    fitSummary(...fields);
    // Refit on text wrapping changes, not on the height change we just made.
    let width = fields[0].clientWidth;
    const observer = new ResizeObserver(() => {
      if (width === fields[0].clientWidth) return;
      width = fields[0].clientWidth;
      fitSummary(...fields);
    });
    observer.observe(fields[0]);
    return () => {
      observer.disconnect();
      for (const field of fields) field.style.height = '';
    };
  }, [expanded, before, summary]);
  const edited = summary !== review.summary
    || (kind === 'category' && title !== (review.label ?? ''))
    || (kind === 'category' && description !== (review.description ?? ''));
  useEffect(() => {
    setSummary(review.summary);
  }, [review.summary]);
  useEffect(() => {
    setTitle(review.label ?? '');
  }, [review.label]);
  useEffect(() => {
    setDescription(review.description ?? '');
  }, [review.description]);
  useEffect(() => {
    const reviewKey = `${kind}:${kind === 'category' ? review.id : (review as SoulSummaryReview).kind}`;
    onDirtyChange(reviewKey, edited);
    return () => onDirtyChange(reviewKey, false);
  }, [edited, kind, onDirtyChange, review]);
  const run = async () => {
    if (disabled) return;
    setBusy(true);
    const reviewKey = `${kind}:${kind === 'category' ? review.id : (review as SoulSummaryReview).kind}`;
    onBusyChange(true, reviewKey);
    try {
      const command = kind === 'category'
        ? (edited ? 'update_category_summary' : 'approve_category')
        : (edited ? 'update_soul_summary' : 'approve_soul_summary');
      const target = kind === 'category' ? { id: review.id } : { kind: (review as SoulSummaryReview).kind };
      const changes = kind === 'category' ? {
        ...(summary !== review.summary ? { summary } : {}),
        ...(title !== (review.label ?? '') ? { title } : {}),
        ...(description !== (review.description ?? '') ? { description } : {}),
      } : { summary };
      const result = await getTransport().invoke<SummaryMutationResponse>(command, {
        ...target,
        ...(edited ? changes : {}),
        displayed_summary: review.summary,
        ...(kind === 'category' ? {
          displayed_title: review.label ?? '',
          displayed_description: review.description ?? '',
        } : {}),
        summaries_revision: revision,
      });
      onDone(result);
    } catch (err) {
      if (String(err) === 'summary_snapshot_stale') onStale();
      else onError(err);
    } finally {
      setBusy(false);
      onBusyChange(false, reviewKey);
    }
  };

  return (
    <article onBlur={kind === 'category' ? undefined : collapseComparisons} className="rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-card)] p-3">
      {kind === 'category' ? (
        <div className="mb-3 space-y-2">
          <div className="flex flex-wrap items-center gap-2 text-xs text-[var(--color-text-tertiary)]">
            <span className="rounded-full border border-[var(--color-border)] px-2 py-0.5 capitalize">{review.category_kind ?? 'topic'}</span>
            <span>{review.active === false ? 'Inactive' : 'Active'}</span>
            {review.last_evidence_at && <span>Evidence: {formatDate(review.last_evidence_at)}</span>}
            {review.last_revised_at && <span>Revised: {formatDate(review.last_revised_at)}</span>}
            <button type="button" data-dossier-toggle aria-label={toggleLabel} title={toggleLabel}
              aria-expanded={expanded} onClick={() => setExpanded(value => !value)}
              className="ml-auto rounded p-1 text-[var(--color-text-secondary)] hover:bg-[var(--color-bg-hover)] hover:text-[var(--color-text-primary)]">
              {expanded ? <FoldVertical size={18} /> : <UnfoldVertical size={18} />}
            </button>
          </div>
          <input readOnly={disabled} className="w-full rounded border border-[var(--color-border)] bg-transparent p-2 text-sm font-medium" value={title} onChange={(e) => setTitle(e.target.value)} />
          <div className="grid gap-2 md:grid-cols-2">
            <p className="min-h-20 whitespace-pre-wrap rounded border border-[var(--color-border)] p-2 text-sm text-[var(--color-text-secondary)]">{review.approved_description ?? ''}</p>
            <textarea readOnly={disabled} className="min-h-20 rounded border border-[var(--color-border)] bg-transparent p-2 text-sm" value={description} onChange={(e) => setDescription(e.target.value)} />
          </div>
        </div>
      ) : <div className="mb-2 text-sm font-medium">{review.label ?? review.id}</div>}
      <div ref={comparison} className="grid gap-2 md:grid-cols-2">
        <ComparisonField sizeClass={sizeClass} autoFit={kind !== 'category'} label={previousUnapproved != null ? 'Previous summary' : 'Approved summary'} value={before} scrollPosition={scrollPosition} />
        <ComparisonField sizeClass={sizeClass} autoFit={kind !== 'category'} label="Proposed summary" value={summary} scrollPosition={scrollPosition} disabled={disabled} onChange={setSummary} />
      </div>
      {kind === 'category' && Boolean(review.citations?.length) && (
        <div className="mt-2">
          <MemoryCitationLinks citations={review.citations} />
        </div>
      )}
      <div className="mt-2 flex gap-2">
        <button disabled={busy || disabled} className="rounded bg-[var(--color-accent)] px-3 py-1 text-sm text-white transition enabled:hover:brightness-110 enabled:focus-visible:outline enabled:focus-visible:outline-2 enabled:focus-visible:outline-offset-2 enabled:focus-visible:outline-[var(--color-accent)] disabled:cursor-not-allowed disabled:opacity-[0.45]" onClick={() => void run()}>{edited ? 'Save + approve' : 'Approve'}</button>
        {kind === 'category' && <button disabled title="Delete not implemented" className="rounded border border-[var(--color-border)] px-3 py-1 text-sm opacity-50">Delete</button>}
      </div>
    </article>
  );
}
