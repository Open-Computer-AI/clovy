import type { AgentId } from "./model";

/**
 * A group you made in the sidebar: a name and the agents you put in it, in
 * your order. An agent sits in one group at a time; an agent in no group of
 * yours stays in its service's group (Fo, Dot, Grok) as before.
 */
export type AgentGroup = { id: string; name: string; members: AgentId[] };

export const NEW_GROUP_NAME = "New group";

/** Where a group's fold choice is kept, beside the service groups' keys. */
export function groupFoldKey(id: string) {
  return `group-${id}`;
}

export function groupOf(groups: readonly AgentGroup[], agent: AgentId) {
  return groups.find((group) => group.members.includes(agent));
}

/**
 * Take an agent out of every group. A group you emptied this way goes too: an
 * empty group would only be a header with nothing under it.
 */
export function ungroup(groups: readonly AgentGroup[], agent: AgentId): AgentGroup[] {
  return groups.flatMap((group) => {
    if (!group.members.includes(agent)) return [group];
    const members = group.members.filter((member) => member !== agent);
    return members.length ? [{ ...group, members }] : [];
  });
}

/**
 * Put an agent in a group at `index` (the end when omitted), taking it out of
 * wherever it was. Moving within the same group reorders it.
 */
export function moveToGroup(
  groups: readonly AgentGroup[],
  agent: AgentId,
  groupId: string,
  index?: number,
): AgentGroup[] {
  const from = groups.find((group) => group.members.includes(agent));
  let at = index;
  // Within one group, the agent's own slot disappears before it lands.
  if (at !== undefined && from?.id === groupId && from.members.indexOf(agent) < at) at -= 1;
  // Only the group the agent left can go: a new, still empty group stays.
  const rest = groups.map((group) =>
    group.members.includes(agent)
      ? { ...group, members: group.members.filter((member) => member !== agent) }
      : group,
  );
  return rest.flatMap((group) => {
    if (group.id !== groupId) return group.id !== from?.id || group.members.length ? [group] : [];
    const members = [...group.members];
    members.splice(
      at === undefined ? members.length : Math.max(0, Math.min(at, members.length)),
      0,
      agent,
    );
    return [{ ...group, members }];
  });
}

/**
 * Make a group, taking its members from wherever they were. It goes right
 * after the group `after` names, or at the end of your groups.
 */
export function createGroup(
  groups: readonly AgentGroup[],
  id: string,
  name: string,
  members: AgentId[] = [],
  after?: string,
): AgentGroup[] {
  const cleared = members.reduce<AgentGroup[]>((list, agent) => ungroup(list, agent), [...groups]);
  const at = cleared.findIndex((group) => group.id === after);
  const next = [...cleared];
  next.splice(at === -1 ? next.length : at + 1, 0, { id, name, members });
  return next;
}

/** Move a group to `index` among your groups, counted after it leaves its old place. */
export function moveGroup(groups: readonly AgentGroup[], id: string, index: number): AgentGroup[] {
  const group = groups.find((each) => each.id === id);
  if (!group) return [...groups];
  const rest = groups.filter((each) => each.id !== id);
  rest.splice(Math.max(0, Math.min(index, rest.length)), 0, group);
  return rest;
}

export function renameGroup(groups: readonly AgentGroup[], id: string, name: string): AgentGroup[] {
  const trimmed = name.trim().slice(0, 40);
  return groups.map((group) =>
    group.id === id ? { ...group, name: trimmed || group.name || NEW_GROUP_NAME } : group,
  );
}

/** Deleting a group never removes an agent: its members go back to their service's group. */
export function deleteGroup(groups: readonly AgentGroup[], id: string): AgentGroup[] {
  return groups.filter((group) => group.id !== id);
}

/** Groups read back from storage, with anything malformed dropped. */
export function savedGroups(value: unknown): AgentGroup[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  return value.flatMap((group) => {
    if (
      !group ||
      typeof group.id !== "string" ||
      typeof group.name !== "string" ||
      !Array.isArray(group.members)
    )
      return [];
    const members = (group.members as unknown[]).filter(
      (member): member is AgentId => typeof member === "string" && !seen.has(member),
    );
    for (const member of members) seen.add(member);
    return [{ id: group.id, name: group.name || NEW_GROUP_NAME, members }];
  });
}
