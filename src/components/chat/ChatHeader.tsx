import { useEffect, useState } from 'react';
import { ChevronLeft, Info } from 'lucide-react';
import { getTransport } from '../../lib/transport';
import { chatReadOnly, ConversationWithTags, type SessionPreview, useChatStore } from '../../stores/chat';
import { Modal } from '../ui/Modal';
import { ScopeEditor } from './ScopeEditor';

interface ChatHeaderProps {
  conversation: ConversationWithTags;
  onBack: () => void;
}

export function ChatHeader({ conversation, onBack }: ChatHeaderProps) {
  const [isEditingTitle, setIsEditingTitle] = useState(false);
  const [editedTitle, setEditedTitle] = useState(conversation.title || '');
  const [memuEnabled, setMemuEnabled] = useState(false);
  const [preview, setPreview] = useState<SessionPreview>();
  const [sendConversation, setSendConversation] = useState(false);
  const [sendSummary, setSendSummary] = useState(true);
  const updateConversationTitle = useChatStore(s => s.updateConversationTitle);
  const endMemuSession = useChatStore(s => s.endMemuSession);
  const isStreaming = useChatStore(s => s.isStreaming);
  const isEndingSession = useChatStore(s => s.isEndingSession);
  const previewId = conversation.atomic_chat_state?.preview_id;
  const recapStatus = conversation.atomic_chat_state?.recap?.outcome.status;

  // Another tab can confirm or cancel while this dialog is open.
  useEffect(() => {
    setPreview(current => current?.preview_id === previewId ? current : undefined);
  }, [previewId]);

  const reviewSession = async () => {
    const result = await endMemuSession();
    if (!result) return;
    setSendConversation(false);
    setSendSummary(result.summary !== null);
    setPreview(result);
  };

  const finishReview = (confirm: boolean) => {
    if (!preview) return;
    setPreview(undefined);
    void endMemuSession(confirm
      ? { action: 'confirm', preview_id: preview.preview_id, send_conversation: sendConversation, send_summary: sendSummary }
      : { action: 'cancel', preview_id: preview.preview_id });
  };

  useEffect(() => {
    let cancelled = false;
    getTransport()
      .invoke<{ enabled: boolean }>('get_memu_review_status')
      .then((status) => {
        if (!cancelled) setMemuEnabled(Boolean(status.enabled));
      })
      .catch(() => {
        if (!cancelled) setMemuEnabled(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const handleTitleSave = async () => {
    if (editedTitle.trim() !== conversation.title) {
      await updateConversationTitle(conversation.id, editedTitle.trim() || 'Untitled');
    }
    setIsEditingTitle(false);
  };

  const handleTitleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter') {
      handleTitleSave();
    } else if (e.key === 'Escape') {
      setEditedTitle(conversation.title || '');
      setIsEditingTitle(false);
    }
  };

  return (
    <div className="flex-shrink-0 border-b border-[var(--color-border)]">
      {/* Top row: Back button and title */}
      <div className="flex items-center gap-3 px-4 py-3">
        <button
          onClick={onBack}
          className="p-1.5 text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)] hover:bg-[var(--color-bg-hover)] rounded transition-colors"
          aria-label="Back to conversations"
        >
          <ChevronLeft className="w-5 h-5" strokeWidth={2} />
        </button>

        {isEditingTitle ? (
          <input
            type="text"
            value={editedTitle}
            onChange={(e) => setEditedTitle(e.target.value)}
            onBlur={handleTitleSave}
            onKeyDown={handleTitleKeyDown}
            autoComplete="off"
            autoCorrect="off"
            autoCapitalize="off"
            spellCheck={false}
            className="flex-1 bg-[var(--color-bg-main)] border border-[var(--color-border)] rounded px-2 py-1 text-[var(--color-text-primary)] focus:outline-none focus:border-[var(--color-accent)]"
            autoFocus
          />
        ) : (
          <h2
            onClick={() => {
              setEditedTitle(conversation.title || '');
              setIsEditingTitle(true);
            }}
            className="flex-1 text-[var(--color-text-primary)] font-medium cursor-pointer hover:text-[var(--color-accent-light)] transition-colors truncate"
            title="Click to edit title"
          >
            {conversation.title || 'New Conversation'}
          </h2>
        )}
        {previewId && !preview && !isEndingSession && (!recapStatus || recapStatus === 'failed') && (
          <button className="text-sm text-[var(--color-text-secondary)] hover:text-[var(--color-text-primary)]"
            onClick={() => endMemuSession({ action: 'cancel', preview_id: previewId })}>Cancel</button>
        )}
        {(memuEnabled || conversation.atomic_chat_state) && !chatReadOnly(conversation) && (
          <button
            onClick={reviewSession}
            disabled={isEndingSession || !!preview || (isStreaming && !conversation.atomic_chat_state)}
            className="px-3 py-1.5 text-sm text-[var(--color-text-secondary)] border border-[var(--color-border)] rounded hover:text-[var(--color-text-primary)] hover:bg-[var(--color-bg-hover)] disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
          >
            {isEndingSession ? 'Please wait...' : conversation.atomic_chat_state?.phase === 'closing' ? 'Retry close-out' : 'End Session'}
          </button>
        )}
      </div>

      {preview && (
        <Modal isOpen title="End Session" width="lg"
          confirmLabel="End Session" onClose={() => finishReview(false)} onConfirm={() => finishReview(true)}>
          <p className="mb-4 whitespace-pre-wrap break-words text-sm text-[var(--color-text-secondary)]">
            {preview.summary ?? 'No summary is available for this session.'}
          </p>
          <fieldset className="space-y-2 text-sm">
            <legend className="mb-2 font-medium">Send to {conversation.soul_id}'s working context and Memorize</legend>
            <label className="flex items-center gap-2">
              <input type="checkbox" autoFocus checked={sendConversation} onChange={e => setSendConversation(e.target.checked)} />
              Conversation
            </label>
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={sendSummary} disabled={preview.summary === null}
                onChange={e => setSendSummary(e.target.checked)} />
              Summary
            </label>
          </fieldset>
        </Modal>
      )}

      {/* Scope editor row */}
      {(conversation.context_meter || conversation.atomic_chat_state) && (
        <div className="px-4 pb-3 text-xs text-[var(--color-text-secondary)]">
          {conversation.atomic_chat_state && <span className="inline-flex items-center gap-1 mr-3">
            {conversation.atomic_chat_state.backend === 'api' ? 'API mode' : 'Claude Code mode'}
            <span title="Required source for this chat's AI responses."><Info className="w-3 h-3" aria-label="Required source for this chat's AI responses." /></span>
          </span>}
          {conversation.context_meter && <span>Estimated context: {conversation.context_meter.estimated_tokens.toLocaleString()} / {conversation.context_meter.limit_tokens.toLocaleString()} tokens
          <meter className="block w-full mt-1" min={0} max={conversation.context_meter.limit_tokens}
            value={conversation.context_meter.estimated_tokens} aria-label="Estimated chat context" /></span>}
        </div>
      )}
      <div className="px-4 pb-3">
        <ScopeEditor conversation={conversation} />
      </div>
    </div>
  );
}
