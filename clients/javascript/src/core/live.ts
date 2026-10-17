export interface LiveIceServer {
  urls: string | string[];
  username?: string;
  credential?: string;
}

export interface LiveSessionDescription {
  type: 'offer' | 'answer';
  sdp: string;
}

export interface LiveIceCandidate {
  candidate: string;
  sdpMid?: string | null;
  sdpMLineIndex?: number | null;
  usernameFragment?: string | null;
}

export type LiveSignal =
  | {
      type: 'description';
      description: LiveSessionDescription;
    }
  | {
      type: 'candidate';
      candidate: LiveIceCandidate;
    }
  | {
      type: 'candidates-complete';
    };

export type LiveClientMessage =
  | {
      action: 'join';
    }
  | {
      action: 'leave';
      /** Omitted to cancel an in-flight join on this connection and path. */
      sessionId?: string;
    }
  | {
      action: 'signal';
      sessionId: string;
      targetParticipantId: string;
      attemptId: string;
      sequence: number;
      signal: LiveSignal;
    };

export type LiveServerEvent =
  | {
      action: 'peer-joined';
      sessionId: string;
      peer: LivePeerInfo;
    }
  | {
      action: 'peer-left';
      sessionId: string;
      participantId: string;
      reason: LiveLeaveReason;
    }
  | {
      action: 'signal';
      sessionId: string;
      fromParticipantId: string;
      attemptId: string;
      sequence: number;
      signal: LiveSignal;
    }
  | {
      action: 'session-closed';
      sessionId: string;
      reason: LiveLeaveReason;
    };

export interface LivePeerInfo {
  participantId: string;
  /** The joining peer creates the offer for this peer relationship. */
  offerer: boolean;
}

export interface LiveJoinResult {
  /** Version of the live signaling payloads used after this join. */
  protocol: 1;
  sessionId: string;
  participantId: string;
  path: string;
  iceServers: LiveIceServer[];
  peers: LivePeerInfo[];
}

export type LiveLeaveReason =
  | 'left'
  | 'connection-closed'
  | 'server-closed'
  | 'peer-failed';
