import newConnectionSecret from "./helpers/newConnectionSecret.ts";
import {
  DATA_SET, RESPONSE, ROUTE_MESSAGE,
  MsgDataSet, MsgType, MsgWrapper, MsgResponse, Payload, new_MsgWrapper, new_MsgRoute, MsgID, RouteResponse, new_RouteResponse, msg_ConnDataSet, MsgRoute, ConnectionSecret, MsgSubscribeToRoute, ON_ROUTE, MsgUnsubscribeFromRoute, OFF_ROUTE, pingMsg, PING, new_MsgResponseWithCode, new_MsgResponseOK, new_MsgGenericError, RouteVerb, new_RouteResponseError, new_SendAndForgetMsgWrapper,
} from "./types.ts";
import { CommunicationStrategy } from "./communicationStrategies/CommunicationStrategy.ts";
import { WebSocketStrategy } from "./communicationStrategies/WebSocketStrategy.ts";
import { HttpStrategy } from "./communicationStrategies/HttpStrategy.ts";

type OpenTransport = {
  status: "open";
  resend: ReturnType<typeof setInterval>;
  heartbeat: ReturnType<typeof setInterval>;
  pingId?: MsgID;
  handshakeId?: MsgID;
  replying: Set<MsgID>;
};

type TransportState =
  | { status: "idle" | "closed" }
  | OpenTransport
  | { status: "grace"; timer: ReturnType<typeof setTimeout> };

export class Connection {
  // Acks should be part of a strategy. E.g, we don't need acks in http.
  private static RESEND_NOT_ANSWERED_MESSAGES_AFTER_MS = 3000;
  private static SEND_LIMIT_PER_SEC = 100;
  private static CLOSE_ON_SERVER_AFTER_MS = 5000;

  private nextMsgId: MsgID = 0;
  private isClient = false;
  private pending = new Map<MsgID, {
    message: MsgWrapper;
    sentAt: number;
    callback?: (response: RouteResponse) => void;
  }>();
  private receivedMessages = new Map<MsgID, MsgResponse | Promise<MsgResponse>>();
  private rateWindowStarted = 0;
  private messagesSentInASecond = 0;
  private header: Record<string, Payload> = Object.create(null);
  private strategy: CommunicationStrategy;
  private state: TransportState = { status: "idle" };
  private generation = 0;
  
  onOpen = () => { };
  onDataSet: (data: [string, Payload]) => void = () => { };
  onRouteMessage: (msgId: MsgID, msg: MsgRoute) => Promise<RouteResponse | void> = async () => { };
  onSubscribeToRoute: (route: string) => void = () => { };
  onUnsubscribeFromRoute: (route: string) => void = () => { };
  onClose: () => void = () => { };
  onClientConnect: () => void = () => { };

  static newClient(strategy: CommunicationStrategy): Connection {
    const conn = new Connection(strategy, newConnectionSecret(), true);
    return conn;
  }

  static newServer(strategy: CommunicationStrategy, onDataSet: (data: [string, Payload]) => void): Connection {
    const conn = new Connection(strategy);
    conn.onDataSet = onDataSet;
    return conn;
  }

  private constructor(strategy: CommunicationStrategy, secret: ConnectionSecret = "", isClient = false) {
    this.strategy = strategy;
    this.header['secret'] = secret;
    this.isClient = isClient;

    this.setupStrategyHandlers();

    if (strategy.isConnected()) this.transportOpened();
  }

  public getSecret(): ConnectionSecret {
    return this.header['secret'] as ConnectionSecret || '';
  }

  public async connect(): Promise<void> {
    if (this.state.status === "closed" || this.state.status === "grace") {
      this.releaseTransport();
      this.setupStrategyHandlers();
    }
    const generation = this.generation;
    await this.strategy.connect();
    if (this.generation === generation && this.strategy.isConnected()) this.transportOpened();
  }

  public close() {
    if (this.state.status !== "closed") {
      this.generation++;
      this.strategy.disconnect();
      this.releaseTransport();
      this.finishClose();
    }
    const pending = [...this.pending.values()];
    this.pending.clear();
    this.receivedMessages.clear();
    for (const request of pending) request.callback?.(new_RouteResponseError("Connection closed"));
  }

  private disconnectTransport() {
    this.generation++;
    this.strategy.disconnect();
    this.transportClosed();
  }

  private transportOpened() {
    if (this.state.status === "open") return;
    this.releaseTransport();
    const state: OpenTransport = {
      status: "open",
      replying: new Set(),
      resend: setInterval(() => {
        if (!this.strategy.isConnected()) return;
        const now = Date.now();
        for (const request of this.pending.values()) {
          if (now - request.sentAt >= Connection.RESEND_NOT_ANSWERED_MESSAGES_AFTER_MS) {
            this.sendWrappedMsg(request.message);
          }
        }
      }, 250),
      heartbeat: setInterval(() => this.checkHeartbeat(state), 5000),
    };
    this.state = state;
    const queued = [...this.pending.values()];
    this.checkHeartbeat(state);
    if (this.state !== state) return;
    if (this.isClient) {
      const secret = this.getSecret();
      state.handshakeId = this.nextMsgId;
      this.post(msg_ConnDataSet("secret", secret), (reply) => {
        if (this.state !== state) return;
        if (reply.error || !Array.isArray(reply.data) || reply.data[0] !== "secret" || reply.data[1] !== secret) {
          this.disconnectTransport();
          return;
        }
        this.onClientConnect();
      });
    }
    for (const request of queued) this.sendWrappedMsg(request.message);
    if (this.state === state) this.onOpen();
  }

  private checkHeartbeat(state: OpenTransport) {
    if (this.state !== state || !this.strategy.isConnected()) return;
    if (state.pingId !== undefined && this.pending.has(state.pingId)) {
      console.error("Pong not received. Closing the connection.");
      this.disconnectTransport();
      return;
    }
    state.pingId = this.nextMsgId;
    this.post(pingMsg, (response) => {
      if (response.error && this.state === state) this.disconnectTransport();
    });
  }

  private releaseTransport() {
    const state = this.state;
    this.state = { status: "idle" };
    if (state.status === "grace") clearTimeout(state.timer);
    if (state.status !== "open") return;
    clearInterval(state.resend);
    clearInterval(state.heartbeat);
    for (const id of [state.pingId, state.handshakeId]) {
      if (id !== undefined) {
        this.pending.delete(id);
      }
    }
  }

  private transportClosed() {
    if (this.state.status === "closed" || this.state.status === "grace") return;
    this.releaseTransport();
    if (this.isClient) {
      this.finishClose();
    } else {
      const timer = setTimeout(() => this.finishClose(), Connection.CLOSE_ON_SERVER_AFTER_MS);
      this.state = { status: "grace", timer };
    }
  }

  private finishClose() {
    this.generation++;
    this.state = { status: "closed" };
    this.onClose();
  }

  public sendToRoute(route: string, verb: RouteVerb, payload: Payload, headers?: Record<string, string>, callback?: (response: RouteResponse) => void) {
    const now = performance.now();
    if (now - this.rateWindowStarted >= 1000) {
      this.rateWindowStarted = now;
      this.messagesSentInASecond = 0;
    }
    if (this.messagesSentInASecond >= Connection.SEND_LIMIT_PER_SEC) {
      callback?.(new_RouteResponseError(`Rate limit of ${Connection.SEND_LIMIT_PER_SEC} messages per second exceeded`));
      return;
    }
    this.messagesSentInASecond++;
    this.post(new_MsgRoute(route, verb, payload === undefined ? "" : payload, headers), callback);
  }

  public sendToRouteAndForget(route: string, verb: RouteVerb, payload: Payload, headers?: Record<string, string>) {
    const msg = new_MsgRoute(route, verb, payload, headers);
    this.postAndForget(msg);
  }

  public post(msg: MsgType, callback?: (response: RouteResponse) => void) {
    if (msg.type === RESPONSE) throw new Error("Responses cannot require an acknowledgement");
    const id = this.nextMsgId++;
    const wrappedMsg = new_MsgWrapper(id, msg);
    this.pending.set(id, { message: wrappedMsg, sentAt: 0, callback });
    if (this.strategy.isConnected()) this.sendWrappedMsg(wrappedMsg);
  }

  /**
   * Send a message and forget about it. If the socket is not open - the message will be dropped. 
   * The message doesn't expect to get a response (acknowledge).
   * If the message is a promise - it will be awaited and then sent.
   * @param msgOrPromise 
   */
  private async postAndForget(msgOrPromise: MsgType | Promise<MsgType>) {
    const session = this.state;
    const msg = await msgOrPromise;
    if (this.state !== session || session.status !== "open") return;

    if (this.strategy.isConnected()) this.sendWrappedMsg(new_SendAndForgetMsgWrapper(msg));
  }

  private sendWrappedMsg(message: MsgWrapper) {
    if (this.state.status !== "open" || !this.strategy.isConnected()) return;
    const request = this.pending.get(message.id);
    if (request) request.sentAt = Date.now();
    const session = this.state;
    const failed = (error: unknown) => {
      if (this.state !== session) return;
      console.error("Error sending message", error);
      this.disconnectTransport();
    };
    try {
      const sent = this.strategy.send(message);
      if (sent) sent.catch(failed);
    } catch (error) {
      failed(error);
    }
  }

  private handleMessage(wrapper: MsgWrapper) {
    const id = wrapper.id;
    // When id is -1 it means that the message doesn't expect a response.
    // And we won't save it in the list of received messages.
    const needsResponse = id !== -1;
    const msg = wrapper.msg;

    const alreadyReceived = needsResponse ? this.receivedMessages.get(id) : null;
    if (alreadyReceived) {
      void this.sendReply(id, alreadyReceived);
      return;
    }

    let response: MsgResponse | Promise<MsgResponse> | null = null;

    try {
      switch (msg.type) {
        case DATA_SET:
          response = this.handleDataSet(id, msg as MsgDataSet);
          break;

        case PING:
          response = new_MsgResponseOK(id, "pong");
          break;

        case RESPONSE:
          this.handleResponse(msg as MsgResponse);
          break;

        case ON_ROUTE:
          response = this.handleRouteSubscription(id, msg as MsgSubscribeToRoute);
          break;

        case OFF_ROUTE:
          response = this.handleRouteUnsubscription(id, msg as MsgUnsubscribeFromRoute);
          break;

        case ROUTE_MESSAGE:
          response = this.handleRouteMessage(id, msg as MsgRoute);
          break;

        default:
          throw new Error("Unknown message type");
      }

    } catch (error) {
      console.error("Error handling message", error);
      response = new_MsgGenericError(id, "Error handling message");
    }

    if (needsResponse) {
      const reply = response ?? new_MsgGenericError(id, "No response");
      if (msg.type !== PING) this.receivedMessages.set(id, reply);
      void this.sendReply(id, reply);
    }
  }

  private async sendReply(id: MsgID, response: MsgResponse | Promise<MsgResponse>) {
    const transport = this.state;
    if (transport.status !== "open") return;
    if (transport.replying.has(id)) {
      await this.postAndForget(new_MsgResponseWithCode(id, 202, "Message is being processed"));
      return;
    }
    transport.replying.add(id);
    try {
      await this.postAndForget(response);
    } finally {
      transport.replying.delete(id);
    }
  }

  private handleDataSet(msgId: MsgID, msg: MsgDataSet): MsgResponse {
    const previous = this.header[msg.key];
    this.header[msg.key] = msg.value;
    try {
      this.onDataSet([msg.key, msg.value]);
    } catch (error) {
      this.header[msg.key] = previous;
      throw error;
    }
    return new_MsgResponseOK(msgId, [msg.key, msg.value]);
  }

  private handleResponse(msg: MsgResponse) {
    const msgId = msg.target;

    if (msg.status === 202) {
      // When the message we sent is being processed we don't need to do anything.
      return;
    }

    let response: RouteResponse;

    if (msg.status === 200) {
      response = new_RouteResponse(msg.data);
    } else {
      response = new_RouteResponseError(msg.data as string);
    }

    const request = this.pending.get(msgId);
    this.pending.delete(msgId);
    request?.callback?.(response);
  }

  private handleRouteSubscription(msgId: number, msg: MsgSubscribeToRoute): MsgResponse {
    this.onSubscribeToRoute(msg.route);

    return new_MsgResponseOK(msgId);
  }

  private handleRouteUnsubscription(msgId: number, msg: MsgUnsubscribeFromRoute): MsgResponse {
    this.onUnsubscribeFromRoute(msg.route);

    return new_MsgResponseOK(msgId);
  }

  private async handleRouteMessage(msgId: number, msg: MsgRoute): Promise<MsgResponse> {
    try {
      const response = await this.onRouteMessage(msgId, msg);
      if (response?.error) return new_MsgResponseWithCode(msgId, 400, response.error);
      return new_MsgResponseOK(msgId, response?.data);
    } catch (error) {
      console.error("Route handler failed", error);
      return new_MsgGenericError(msgId, "Error handling message");
    }
  }

  /**
   * Sets a new communication strategy for the connection.
   * This method will close the current connection, set the new strategy, and then reconnect.
   * @param newStrategy The new communication strategy to use
   */
  public async setStrategy(newStrategy: CommunicationStrategy): Promise<void> {
    const previous = this.strategy;
    this.generation++;
    this.releaseTransport();
    previous.disconnect();
    this.strategy = newStrategy;
    this.setupStrategyHandlers();
    await this.connect();
  }

  /**
   * Returns the type of the current communication strategy.
   * @returns 'websocket' if the current strategy is WebSocketStrategy, 'http' if it's HttpStrategy
   * @throws Error if the strategy type is unknown
   */
  public getStrategyType(): 'websocket' | 'http' {
    if (this.strategy instanceof WebSocketStrategy) {
      return 'websocket';
    } else if (this.strategy instanceof HttpStrategy) {
      return 'http';
    }
    throw new Error("Unknown strategy type");
  }

  private setupStrategyHandlers() {
    const generation = ++this.generation;
    this.strategy.onMessage((message) => {
      if (this.generation === generation && this.state.status === "open") this.handleMessage(message);
    });
    this.strategy.onClose(() => {
      if (this.generation === generation) this.transportClosed();
    });
    this.strategy.onOpen(() => {
      if (this.generation === generation) this.transportOpened();
    });
    return generation;
  }
}
