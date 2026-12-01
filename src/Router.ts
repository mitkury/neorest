import { Connection } from "./Connection.ts";
import { WebSocketStrategy } from "./communicationStrategies/WebSocketStrategy.ts";
import { type Key, pathToRegexp, regexpToFunction } from "./helpers/pathsToRegexp.ts";
import {
  type ConnectionSecret,
  type MsgRoute,
  new_RouteResponse,
  new_RouteResponseError,
  type Payload,
  type RouteResponse,
  type RouteVerb,
} from "./types.ts";

export type RequestContext = {
  params: Record<string, string>;
  sender: Connection;
  data: Payload;
  headers: Record<string, string>;
  error?: string;
  response: Payload;
  route: string;
};

type RouteHandler = (ctx: RequestContext) => void | Promise<void>;
type BroadcastValidator = (conn: Connection, params: Record<string, string>) => boolean | Promise<boolean>;

function compileRoute(route: string) {
  const keys: Key[] = [];
  const regexp = pathToRegexp(route, keys);
  return {
    pattern: regexp.toString(),
    match: regexpToFunction(regexp, keys, { decode: decodeURIComponent }),
  };
}

type InRoute = ReturnType<typeof compileRoute> & { verb: RouteVerb; handler: RouteHandler };
type OutRoute = ReturnType<typeof compileRoute> & { validate: BroadcastValidator };
type Subscription = {
  checks: { validate: BroadcastValidator; params: Record<string, string> }[];
  delivery: Promise<void>;
};

export class Router {
  private connections = new Map<ConnectionSecret, Connection>();
  private subscriptions = new Map<Connection, Map<string, Subscription>>();
  private inRoutes: InRoute[] = [];
  private outRoutes: OutRoute[] = [];

  async addSocket(socket: WebSocket, reconnectSecret: ConnectionSecret | null): Promise<Connection> {
    const strategy = new WebSocketStrategy(socket);
    const existing = reconnectSecret ? this.connections.get(reconnectSecret) : undefined;
    if (existing) {
      await existing.setStrategy(strategy);
      return existing;
    }

    let sessionSecret = reconnectSecret;
    const conn = Connection.newServer(strategy, ([key, value]) => {
      if (key !== "secret") return;
      if (typeof value !== "string" || !value || (sessionSecret && value !== sessionSecret)) {
        throw new Error("Invalid session handshake");
      }
      const owner = this.connections.get(value);
      if (owner && owner !== conn) throw new Error("Session is already registered");
      this.connections.set(value, conn);
      sessionSecret = value;
    });
    conn.onRouteMessage = (_, msg) => {
      if (this.connections.get(conn.getSecret()) !== conn) {
        return Promise.resolve(new_RouteResponseError("Session handshake required"));
      }
      return this.handleRouteMessage(conn, msg);
    };
    conn.onSubscribeToRoute = (path) => this.subscribeConnectionToRoute(path, conn.getSecret());
    conn.onUnsubscribeFromRoute = (path) => this.unsubsctibeConnectionFromRoute(path, conn.getSecret());
    conn.onClose = () => {
      if (sessionSecret && this.connections.get(sessionSecret) === conn) {
        this.connections.delete(sessionSecret);
      }
      this.subscriptions.delete(conn);
    };
    await conn.connect();
    return conn;
  }

  private async handleRouteMessage(conn: Connection, msg: MsgRoute): Promise<RouteResponse> {
    let matchedPath = false;
    for (const route of this.inRoutes) {
      const matched = route.match(msg.route);
      if (!matched) continue;
      matchedPath = true;
      if (route.verb !== msg.verb) continue;
      const ctx: RequestContext = {
        params: matched.params,
        sender: conn,
        data: msg.data,
        headers: msg.headers ?? {},
        response: undefined,
        route: msg.route,
      };
      await route.handler(ctx);
      return ctx.error ? new_RouteResponseError(ctx.error) : new_RouteResponse(ctx.response);
    }
    return new_RouteResponseError(
      matchedPath
        ? `Route "${msg.route}" does not support verb "${msg.verb}"`
        : `Unknown route "${msg.route}"`,
    );
  }

  private setInRoute(path: string, verb: RouteVerb, handler: RouteHandler): this {
    const route = { ...compileRoute(path), verb, handler };
    const index = this.inRoutes.findIndex((r) => r.pattern === route.pattern && r.verb === verb);
    if (index === -1) this.inRoutes.push(route);
    else this.inRoutes[index] = route;
    return this;
  }

  onPost(route: string, handler: RouteHandler): this {
    return this.setInRoute(route, "POST", handler);
  }
  onGet(route: string, handler: RouteHandler): this {
    return this.setInRoute(route, "GET", handler);
  }
  onDelete(route: string, handler: RouteHandler): this {
    return this.setInRoute(route, "DELETE", handler);
  }

  setOutRoute(path: string, validate: BroadcastValidator): number {
    const route = { ...compileRoute(path), validate };
    const index = this.outRoutes.findIndex((r) => r.pattern === route.pattern);
    if (index !== -1) return index;
    return this.outRoutes.push(route) - 1;
  }

  onValidateBroadcast(route: string, validate: BroadcastValidator): this {
    this.setOutRoute(route, validate);
    return this;
  }

  post(route: string, conn: Connection, payload: Payload) {
    if (this.connections.get(conn.getSecret()) !== conn) throw new Error("Connection is not registered");
    conn.sendToRoute(route, "POST", payload);
  }

  broadcastPost(route: string, payload: Payload, exceptConn?: Connection) {
    this.internalBroadcast(route, "POST", payload, exceptConn);
  }

  broadcastDeletion(route: string, payload: Payload, exceptConn?: Connection) {
    this.internalBroadcast(route, "DELETE", payload, exceptConn);
  }

  broadcastUpdate(route: string, payload: Payload, exceptConn?: Connection) {
    this.internalBroadcast(route, "UPDATE", payload, exceptConn);
  }

  subscribeConnectionToRoute(path: string, connSecret: ConnectionSecret) {
    const conn = this.connections.get(connSecret);
    if (!conn) throw new Error("Connection is not registered");
    const routes = this.subscriptions.get(conn) ?? new Map<string, Subscription>();
    if (routes.has(path)) return;
    const checks = [];
    for (const route of this.outRoutes) {
      const matched = route.match(path);
      if (matched) checks.push({ validate: route.validate, params: matched.params });
    }
    if (!checks.length) throw new Error(`Unknown broadcast route "${path}"`);
    routes.set(path, { checks, delivery: Promise.resolve() });
    this.subscriptions.set(conn, routes);
  }

  unsubsctibeConnectionFromRoute(path: string, connSecret: ConnectionSecret) {
    const conn = this.connections.get(connSecret);
    if (!conn) throw new Error("Connection is not registered");
    this.subscriptions.get(conn)?.delete(path);
  }

  private internalBroadcast(
    path: string,
    action: "POST" | "DELETE" | "UPDATE",
    data: Payload,
    except?: Connection,
  ) {
    for (const [conn, routes] of this.subscriptions) {
      const sub = routes.get(path);
      if (!sub || conn === except) continue;
      sub.delivery = sub.delivery.then(async () => {
        if (this.subscriptions.get(conn)?.get(path) !== sub) return;
        for (const check of sub.checks) {
          if (await check.validate(conn, check.params)) {
            if (this.subscriptions.get(conn)?.get(path) === sub) conn.sendToRoute(path, action, data);
            return;
          }
        }
      }).catch((error) => console.error("Broadcast validation failed", error));
    }
  }
}
