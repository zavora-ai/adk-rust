/**
 * "Confirm it's you" for a change that adds an agent or lets one do more at high risk (spec 3.3
 * §7.2): the server binds a challenge to exactly this command, the person's passkey on this
 * computer answers it, and the server makes the change with presence confirmed. The plain
 * command route never makes such a change.
 */
import { confirmWithPasskey } from "../phone/passkey";
import type { Post } from "../phone/passkey";
import type { AgentCommand, AgentOutcome } from "./types";

export function confirmAgentChange(post: Post, command: AgentCommand): Promise<AgentOutcome> {
  return confirmWithPasskey(post, "/surface/agents/confirm", { command });
}
