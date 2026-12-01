import { Connection } from "./Connection.ts";
import type { CommunicationStrategy } from "./communicationStrategies/CommunicationStrategy.ts";
import { WebSocketStrategy } from "./communicationStrategies/WebSocketStrategy.ts";
import { HttpStrategy } from "./communicationStrategies/HttpStrategy.ts";
import {
  new_MsgSubscribeToRoute,
  new_MsgUnsubscribeFromRoute,
  type Payload,
  type RouteResponse,
  type RouteVerb,
} from "./types.ts";

type ClientState =
  | { status: "connecting" | "connected" | "closed" }
  | { status: "retrying"; timer: ReturnType<typeof setTimeout> };

type Subscription = {
  callback: (broadcast: { action: "POST" | "DELETE" | "UPDATE"; data: Payload }) => void;
  state:
    | { status: "waiting" | "subscribing"; resolve: () => void; reject: (error: Error) => void }
    | { status: "active" };
};

export class Client {
  private conn: Connection;
  private state: ClientState = { status: "connecting" };
  private url: string;
  private subscribedRoutes = new Map<string, Subscription>();
  private attempt = 0;

  constructor(url?: string, strategyType: 'websocket' | 'http' = 'websocket') {
    if (!url) throw new Error("URL is required to create a client connection");
    this.url = url;
    this.conn = Connection.newClient(this.createStrategy(strategyType, url));
    this.setupConnectionHandlers();
    const attempt = this.attempt;
    void this.conn.connect().catch(() => {
      if (this.attempt === attempt) this.scheduleReconnect();
    });
  }

  private createStrategy(type: 'websocket' | 'http', url: string): CommunicationStrategy {
    switch (type) {
      case 'websocket':
        return new WebSocketStrategy(url);
      case 'http':
        return new HttpStrategy(url);
      default:
        throw new Error(`Unsupported strategy type: ${type}`);
    }
  }

  private setupConnectionHandlers() {
    this.conn.onRouteMessage = async (_, msg) => {
      const sub = this.subscribedRoutes.get(msg.route);
      if (sub && (msg.verb === "POST" || msg.verb === "DELETE" || msg.verb === "UPDATE")) {
        sub.callback({ data: msg.data, action: msg.verb });
      }
    };

    this.conn.onClientConnect = () => {
      if (this.state.status === "closed" || this.state.status === "retrying") return;
      console.log("Connected to a server");
      this.state = { status: "connected" };
      for (const [route, sub] of this.subscribedRoutes) {
        if (sub.state.status === "waiting") {
          this.subscribe(route, sub);
        } else if (sub.state.status === "active") {
          this.conn.post(new_MsgSubscribeToRoute(route), (response) => {
            if (response.error) console.error(`Failed to resubscribe to route "${route}"`, response.error);
          });
        }
      }
    };

    this.conn.onClose = () => this.scheduleReconnect();
  }

  public getURL() {
    return this.url;
  }

  public isConnected() {
    return this.state.status === "connected";
  }

  private static getUrlWithSecret(url: string, secret: string): string {
    const urlObject = new URL(url);
    urlObject.searchParams.set('secret', secret);
    return urlObject.toString();
  }

  private scheduleReconnect() {
    if (this.state.status === "closed" || this.state.status === "retrying") return;
    this.attempt++;
    console.error("Connection closed, re-connecting...");
    const timer = setTimeout(() => {
      if (this.state.status !== "retrying" || this.state.timer !== timer) return;
      void this.setUrl(this.url).catch((error) => console.error("Reconnection failed", error));
    }, 500);
    this.state = { status: "retrying", timer };
  }

  public async setUrl(url: string, strategyType?: 'websocket' | 'http'): Promise<void> {
    const sameOrigin = new URL(url).origin === new URL(this.url).origin;
    const destination = sameOrigin ? Client.getUrlWithSecret(url, this.conn.getSecret()) : url;
    const strategy = this.createStrategy(strategyType ?? this.conn.getStrategyType(), destination);
    if (!sameOrigin) {
      this.close();
      this.conn = Connection.newClient(strategy);
      this.setupConnectionHandlers();
    }
    if (this.state.status === "retrying") clearTimeout(this.state.timer);
    this.url = url;
    this.state = { status: "connecting" };
    const attempt = ++this.attempt;
    try {
      if (sameOrigin) await this.conn.setStrategy(strategy);
      else await this.conn.connect();
    } catch (error) {
      if (this.attempt === attempt) this.scheduleReconnect();
      throw error;
    }
  }

  public close() {
    if (this.state.status === "retrying") clearTimeout(this.state.timer);
    this.state = { status: "closed" };
    this.attempt++;
    for (const sub of this.subscribedRoutes.values()) {
      if (sub.state.status !== "active") {
        sub.state.reject(new Error("Client closed"));
      }
    }
    this.subscribedRoutes.clear();
    this.conn.close();
  }

  public get(route: string, headers?: Record<string, string>) {
    return this.sendToRoute(route, "GET", "", headers);
  }

  public delete(route: string, headers?: Record<string, string>) {
    return this.sendToRoute(route, "DELETE", "", headers);
  }

  public post(route: string, payload?: Payload, headers?: Record<string, string>): Promise<RouteResponse> {
    return this.sendToRoute(route, "POST", payload, headers);
  }

  public postAndForget(route: string, payload?: Payload, headers?: Record<string, string>) {
    this.conn.sendToRouteAndForget(route, "POST", payload, headers);
  }

  private sendToRoute(
    route: string,
    verb: RouteVerb,
    payload?: Payload,
    headers?: Record<string, string>,
  ): Promise<RouteResponse> {
    // Throw an exception if the route contains invalid characters.
    if (!/^[a-zA-Z0-9_\/-]+$/.test(route)) {
      // Be explicit about colons, because users may send them by accident.
      // The server uses colons for route parameters.
      if (route.includes(":")) {
        throw new Error(`Route "${route}" contains colons ':' which is not allowed. Colons are reserved for route parameters.`);
      }

      throw new Error(`Route "${route}" contains invalid characters. Only alphanumeric characters, forward slashes, dashes and underscores are allowed.`);
    }

    if (this.state.status === "closed") return Promise.resolve({ data: "", error: "Client closed" });
    return new Promise(resolve => this.conn.sendToRoute(route, verb, payload, headers, resolve));
  }

  public on(
    route: string,
    callback: (
      broadcast: { action: "POST" | "DELETE" | "UPDATE"; data: Payload },
    ) => void,
  ): Promise<void> {
    if (this.state.status === "closed") return Promise.reject(new Error("Client closed"));
    if (this.subscribedRoutes.has(route)) {
      return Promise.reject(new Error(`Route "${route}" already has a subscription`));
    }
    return new Promise((resolve, reject) => {
      const sub: Subscription = { callback, state: { status: "waiting", resolve, reject } };
      this.subscribedRoutes.set(route, sub);
      if (this.isConnected()) this.subscribe(route, sub);
    });
  }

  private subscribe(route: string, sub: Subscription) {
    const state = sub.state;
    if (state.status !== "waiting") return;
    sub.state = { ...state, status: "subscribing" };
    this.conn.post(new_MsgSubscribeToRoute(route), (response) => {
      if (this.subscribedRoutes.get(route) !== sub) return;
      if (response.error) {
        this.subscribedRoutes.delete(route);
        state.reject(new Error(`Failed to subscribe to route "${route}"`));
      } else {
        sub.state = { status: "active" };
        state.resolve();
      }
    });
  }

  public off(route: string) {
    const sub = this.subscribedRoutes.get(route);
    if (!sub) return;
    this.subscribedRoutes.delete(route);
    if (sub.state.status !== "active") {
      sub.state.reject(new Error(`Subscription to "${route}" cancelled`));
      if (sub.state.status === "waiting") return;
    }
    this.conn.post(new_MsgUnsubscribeFromRoute(route), (response) => {
      if (response.error) {
        console.error(`Failed to unsubscribe from route "${route}"`);
        return;
      }
    });
  }
}

