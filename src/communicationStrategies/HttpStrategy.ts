import { CommunicationStrategy } from "./CommunicationStrategy.ts";
import { MsgWrapper } from "../types.ts";

// @TODO: it probably should be 'HttpClientStrategy' 
// where server http strategy will be different and will
// involve listening for requests using an http server.
type PollState =
  | { status: "disconnected" }
  | { status: "polling"; interval: ReturnType<typeof setInterval> };

export class HttpStrategy implements CommunicationStrategy {
  private state: PollState = { status: "disconnected" };
  private messageCallback: ((message: MsgWrapper) => void) | null = null;
  private closeCallback: (() => void) | null = null;
  private openCallback: (() => void) | null = null;

  constructor(private url: string) {}

  async connect(): Promise<void> {
    if (this.state.status === "polling") return;
    const interval = setInterval(() => this.poll(session), 1000);
    const session = { status: "polling", interval } as const;
    this.state = session;
    if (this.openCallback) {
      this.openCallback();
    }
  }

  disconnect(): void {
    if (this.state.status === "disconnected") return;
    clearInterval(this.state.interval);
    this.state = { status: "disconnected" };
    if (this.closeCallback) {
      this.closeCallback();
    }
  }

  async send(message: MsgWrapper): Promise<void> {
    if (!this.isConnected()) {
      throw new Error("HTTP connection is not established");
    }

    // @TODO: send message to a route from the message if it's a route message
    // @TODO: look at the response and see if it's an ack for a message we sent
    await fetch(this.url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(message),
    });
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
    return this.state.status === "polling";
  }

  private async poll(session: Extract<PollState, { status: "polling" }>): Promise<void> {
    if (this.state !== session) return;
    try {
      const response = await fetch(this.url);
      if (response.ok) {
        const message = await response.json() as MsgWrapper;
        if (this.state === session) this.messageCallback?.(message);
      }
    } catch (error) {
      if (this.state !== session) return;
      console.error("Error polling for messages:", error);
      this.disconnect();
    }
  }
}
