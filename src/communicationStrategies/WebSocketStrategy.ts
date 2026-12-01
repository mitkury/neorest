import type { CommunicationStrategy } from "./CommunicationStrategy.ts";
import type { MsgWrapper } from "../types.ts";

type SocketState =
  | { status: "disconnected" }
  | { status: "connecting"; socket: WebSocket; ready: Promise<void>; reject: (error: unknown) => void }
  | { status: "open"; socket: WebSocket };

export class WebSocketStrategy implements CommunicationStrategy {
  private state: SocketState = { status: "disconnected" };
  private messageCallback?: (message: MsgWrapper) => void;
  private closeCallback?: () => void;
  private openCallback?: () => void;

  constructor(private endpoint: string | WebSocket) {}

  async connect(): Promise<void> {
    if (this.state.status === "open") return;
    if (this.state.status === "connecting") return this.state.ready;

    const socket = typeof this.endpoint === "string" ? new WebSocket(this.endpoint) : this.endpoint;
    if (socket.readyState > WebSocket.OPEN) throw new Error("WebSocket has already closed");
    const { promise: ready, resolve, reject } = Promise.withResolvers<void>();
    const attempt = { status: "connecting", socket, ready, reject } as const;
    this.state = attempt;

    const opened = () => {
      if (this.state !== attempt) return;
      this.state = { status: "open", socket };
      resolve();
      this.openCallback?.();
    };
    socket.onopen = opened;
    socket.onerror = (error) => {
      if (this.state === attempt) {
        this.disconnect(error);
      }
    };
    socket.onmessage = (event) => {
      if (this.state.status === "open" && this.state.socket === socket) {
        this.messageCallback?.(JSON.parse(event.data) as MsgWrapper);
      }
    };
    socket.onclose = () => {
      if (this.state.status === "disconnected" || this.state.socket !== socket) return;
      if (this.state === attempt) reject(new Error("WebSocket closed before opening"));
      this.state = { status: "disconnected" };
      this.closeCallback?.();
    };
    if (socket.readyState === WebSocket.OPEN) opened();
    return ready;
  }

  disconnect(error: unknown = new Error("WebSocket disconnected before opening")): void {
    const state = this.state;
    if (state.status === "disconnected") return;
    this.state = { status: "disconnected" };
    if (state.status === "connecting") state.reject(error);
    state.socket.close();
    this.closeCallback?.();
  }

  send(message: MsgWrapper): void {
    if (this.state.status !== "open" || this.state.socket.readyState !== WebSocket.OPEN) {
      throw new Error("WebSocket is not connected");
    }
    this.state.socket.send(JSON.stringify(message));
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
    return this.state.status === "open" && this.state.socket.readyState === WebSocket.OPEN;
  }
}
