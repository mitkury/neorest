import type { CommunicationStrategy } from "./CommunicationStrategy.ts";
import type { MsgWrapper } from "../types.ts";

type PollSession = {
  controller: AbortController;
  writes: Promise<void>;
  timer?: ReturnType<typeof setTimeout>;
};

export class HttpStrategy implements CommunicationStrategy {
  private session?: PollSession;
  private messageCallback?: (message: MsgWrapper) => void;
  private closeCallback?: () => void;
  private openCallback?: () => void;

  constructor(private url: string) {}

  async connect(): Promise<void> {
    if (this.session) return;
    const session: PollSession = { controller: new AbortController(), writes: Promise.resolve() };
    this.session = session;
    this.schedulePoll(session);
    this.openCallback?.();
  }

  disconnect(): void {
    const session = this.session;
    if (!session) return;
    this.session = undefined;
    clearTimeout(session.timer);
    session.controller.abort();
    this.closeCallback?.();
  }

  async send(message: MsgWrapper): Promise<void> {
    const session = this.session;
    if (!session) throw new Error("HTTP connection is not established");
    const write = session.writes.then(async () => {
      session.controller.signal.throwIfAborted();
      const response = await fetch(this.url, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(message),
        signal: session.controller.signal,
      });
      await response.body?.cancel();
      if (!response.ok) throw new Error(`HTTP send failed with status ${response.status}`);
    });
    session.writes = write.catch(error => this.transportFailed(session, error));
    return write;
  }

  onMessage(callback: (message: MsgWrapper) => void): void {
    this.messageCallback = callback;
  }

  onClose(callback: () => void): void {
    this.closeCallback = callback;
  }

  onOpen(callback: () => void): void {
    this.openCallback = callback;
  }

  isConnected(): boolean {
    return this.session !== undefined;
  }

  private schedulePoll(session: PollSession) {
    session.timer = setTimeout(() => this.poll(session), 1000);
  }

  private async poll(session: PollSession): Promise<void> {
    try {
      const response = await fetch(this.url, { signal: session.controller.signal });
      if (!response.ok) throw new Error(`HTTP poll failed with status ${response.status}`);
      if (response.status !== 204) {
        const message = await response.json() as MsgWrapper;
        if (this.session === session) this.messageCallback?.(message);
      }
      if (this.session === session) this.schedulePoll(session);
    } catch (error) {
      this.transportFailed(session, error);
    }
  }

  private transportFailed(session: PollSession, error: unknown) {
    if (this.session !== session) return;
    console.error("HTTP transport failed", error);
    this.disconnect();
  }
}
