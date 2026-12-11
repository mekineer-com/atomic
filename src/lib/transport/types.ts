export interface Transport {
  invoke<T>(command: string, args?: Record<string, unknown>, options?: { signal?: AbortSignal; workspace?: boolean }): Promise<T>;
  subscribe<T>(event: string, callback: (payload: T) => void): () => void;
  connect(): Promise<void>;
  disconnect(): void;
  isConnected(): boolean;
  setDatabaseId(databaseId: string | null): void;
  setWorkspaceMode(enabled: boolean): void;
  readonly mode: 'http';
  onConnectionChange?: (connected: boolean) => void;
}

export interface HttpTransportConfig {
  baseUrl: string;
  authToken: string;
}

export interface EntityMergedEvent {
  keep_id: string;
  duplicate_id: string;
}
