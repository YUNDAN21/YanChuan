import type { SpeakerEdit, Speakers, TranscriptEntry, VoicePick } from '../../protocol/types';

// Only an explicit matching name can reuse an already assigned clip.
// An empty assignment denotes a manual move to an unnamed group.
export function conflictingAssignment(clip: VoicePick, name: string) {
  const target = name.trim();
  return clip.assigned?.find(a => !a.name || a.name !== target);
}

export function participantLabel(names?: string[], voiceEnabled?: boolean) {
  if (!names) return '参会人';
  if (voiceEnabled === true) return names.length ? '仅匹配 ' + names.length + ' 人' : '匹配全部声纹';
  if (voiceEnabled === false) return names.length ? '参会人 · ' + names.length : '仅按声音分组';
  return names.length ? '参会人 · ' + names.length : '参会人 · 未填名单';
}

export function roster(input: string) {
  const names = input.split(/[\r\n,，、]+/).map(name => name.trim()).filter(Boolean);
  if (names.length > 64) throw new Error('本次名单最多 64 人。');
  if (names.some(name => !/^[\p{L}\p{N} .·_’'()（）-]{1,40}$/u.test(name) || !/[\p{L}\p{N}]/u.test(name)))
    throw new Error('姓名限 40 字，可用文字、数字、空格、间隔号、连字符、下划线、撇号和括号。');
  if (new Set(names.map(name => name.toLowerCase())).size !== names.length)
    throw new Error('参会人姓名重复，请使用不同的称呼。');
  return names;
}
export function groupName(group: number) {
  if (group === 0) return '未区分';
  // Partial reviews can allocate IDs above the reserved manual range.
  return group >= 33 && group <= 64 ? '手动分组 ' + (group - 32) : '发言人 ' + group;
}
// Roster bindings and explicit moves always refer to the original numbering.
export function effectiveGroup(s: Speakers, id: number, edit = s.settings) {
  const anchor = edit.review_links?.[id];
  if (anchor !== undefined) {
    const target = s.labels?.[anchor];
    return { reviewed: true, group: target?.reviewed ? target.group : 0 };
  }
  const group = edit.overrides[id] ?? s.turns[id] ?? 0;
  const voice = s.labels?.[id];
  const original = edit.overrides[id] !== undefined || !!edit.bindings[group];
  return voice?.reviewed && !original
    ? { reviewed: true, group: voice.group }
    : { reviewed: false, group };
}
// Use only the effective review group. Live group numbers can coincide.
export function reviewedNames(speakers?: Speakers) {
  const names = new Map<number, string>();
  if (!speakers) return names;
  for (const [key, label] of Object.entries(speakers.labels ?? {})) {
    const id = Number(key);
    if (!label.reviewed || !label.name || speakers.turns[id] === undefined) continue;
    if (speakers.settings.review_links?.[id] !== undefined && !label.manual) continue;
    const { group, reviewed } = effectiveGroup(speakers, id);
    if (!reviewed || !group) continue;
    const previous = names.get(group);
    names.set(group, previous === undefined || previous === label.name ? label.name : '');
  }
  return names;
}

export function unassigned(speakers: Speakers | undefined, id: number) {
  if (!speakers) return true;
  const label = speakers.labels?.[id];
  const moved = speakers.settings.overrides[id] !== undefined || speakers.settings.review_links?.[id] !== undefined;
  return effectiveGroup(speakers, id).group === 0 && !(label?.name && (label.manual || !moved));
}

export function speakerPerson(s: Speakers, id: number) {
  const { group, reviewed } = effectiveGroup(s, id);
  const label = s.labels?.[id];
  const bound = reviewed ? undefined : s.settings.bindings[group];
  const applied = label?.manual || (!bound && s.settings.overrides[id] === undefined && s.settings.review_links?.[id] === undefined);
  const person = applied && label?.name ? label.name : bound;
  const mode = !person ? (applied && label?.suggestion ? 'suggested' : 'group')
    : applied && !label?.manual ? 'auto' : 'confirmed';
  return { mode, person, group, reviewed };
}

// Reserve one colour per named participant before reusing the six-colour palette.
export function speakerPalette(s?: Speakers) {
  const palette = new Map<string, number>();
  function add(name?: string) {
    if (name && !palette.has(name)) palette.set(name, palette.size % 6);
  }
  if (s) {
    s.settings.participants?.forEach(add);
    Object.values(s.settings.bindings).forEach(add);
    for (const label of Object.values(s.labels ?? {})) add(label.name);
  }
  return palette;
}

export function speakerStyle(s: Speakers, id: number, palette: ReadonlyMap<string, number>) {
  const { mode, person, group } = speakerPerson(s, id);
  return { mode, tone: (person ? palette.get(person) : undefined) ?? group % 6 };
}

// The identity is stable when its display name changes. Never parse a name
// as a group number, including legacy names such as “发言人3”.
export function speakerIdentity(s: Speakers, id: number) {
  const { person, group, reviewed } = speakerPerson(s, id);
  const key = person ? 'name:' + person : group ? (reviewed ? 'review:' : 'group:') + group : '';
  const alias = key && s.settings.display_names?.[key];
  return { key, label: alias || person || (reviewed && group ? '发言人 ' + group : groupName(group)), alias, person, group, reviewed };
}

export function speakerLabel(speakers: Speakers | undefined, id: number) {
  if (!speakers || speakers.turns[id] === undefined) return '';
  const { mode } = speakerPerson(speakers, id);
  const { alias, label: display } = speakerIdentity(speakers, id);
  const voice = speakers.labels?.[id];
  const suggestion = voice?.suggestion;
  const hint = suggestion && (speakers.settings.display_names?.['name:' + suggestion] || suggestion);
  const label = display + (mode === 'auto' ? ' · 自动'
    : mode === 'confirmed' && voice?.manual ? ' ✓'
    : mode === 'suggested' && hint && !alias ? ' · 可能是' + hint : '');
  const source = speakers.sources?.[id];
  if (!source) return label;
  const names = { microphone: '本机麦克风', system: '系统声音', mixed: '两路声音' };
  return names[source] + ' · ' + label;
}

export interface SpeakerChoice {
  label: string; name?: string; group?: number; anchor?: number;
}
export function choiceKey(choice: SpeakerChoice) {
  return choice.name ? 'name:' + choice.name : (choice.anchor === undefined ? 'group:' : 'review:') + choice.group;
}

export function speakerChoices(s: Speakers): SpeakerChoice[] {
  const names = new Set<string>();
  const groups = new Map<string, SpeakerChoice>();
  for (const id of Object.keys(s.turns).map(Number)) {
    const { key, label, person, group, reviewed } = speakerIdentity(s, id);
    if (person) names.add(person);
    else if (group && !groups.has(key)) groups.set(key, {
      label, group, anchor: reviewed ? s.settings.review_links?.[id] ?? id : undefined,
    });
  }
  for (const name of s.settings.participants) names.add(name);
  const choices: SpeakerChoice[] = [...names].map(name => ({
    label: s.settings.display_names?.['name:' + name] || name, name,
  }));
  for (const choice of groups.values()) {
    const { group, anchor } = choice;
    const duplicate = groups.has((anchor === undefined ? 'review:' : 'group:') + group);
    const suffix = duplicate ? (anchor === undefined ? ' · 原分组' : ' · 会后分组') : '';
    choices.push({ ...choice, label: choice.label + suffix });
  }
  return choices;
}

export function reservedSpeakerName(value: string) {
  return /^(?:(?:发言人|手动分组|会后分组)\s*\d+|未区分)$/.test(value.trim());
}

export function speakerGroups(turns: Speakers['turns'], overrides: SpeakerEdit['overrides']) {
  return [...new Set([...Object.values(turns), ...Object.values(overrides)])]
    .filter(group => group > 0).sort((a, b) => a - b);
}
export function cleanEdit(turns: Speakers['turns'], edit: SpeakerEdit, input: string): SpeakerEdit {
  const participants = roster(input);
  const groups = speakerGroups(turns, edit.overrides);
  const bindings: Record<number, string> = {};
  for (const group of groups) {
    const name = edit.bindings[group];
    if (name && !participants.includes(name)) throw new Error('该姓名仍在使用。请先为对应分组选择其他姓名或「不指定姓名」，再从名单中移除。');
    if (name) bindings[group] = name;
  }
  return { ...edit, bindings, participants };
}

// Re-evaluate the acoustic link after any correction or post-meeting regrouping.
// Keep entry IDs independent for editing, selection, playback and undo.
export function continuesSpeaker(s: Speakers | undefined, previous: number | undefined, id: number) {
  if (!s || previous === undefined || s.continuations?.[id] !== previous ||
      s.sources?.[id] === 'mixed' || s.sources?.[id] !== s.sources?.[previous] ||
      unassigned(s, id) || unassigned(s, previous)) return false;
  const a = speakerPerson(s, previous), b = speakerPerson(s, id);
  if (a.person || b.person) return !!a.person && a.person === b.person;
  if (a.mode === 'suggested' || b.mode === 'suggested') return false;
  return a.group === b.group && effectiveGroup(s, previous).reviewed === effectiveGroup(s, id).reviewed;
}

type Member = ReturnType<typeof speakerIdentity> & { first: TranscriptEntry; count: number };
export interface ReviewRow {
  group: number;
  first: TranscriptEntry;
  editable?: TranscriptEntry;
  anchor?: number;
  count: number;
  protectedCount: number;
  members: Map<string, Member>;
}

// Use the same identity and source of membership as the transcript. A name
// on just one entry must not be shown as the owner of an entire group.
export function reviewRows(s: Speakers, entries: TranscriptEntry[]) {
  const rows = new Map<number, ReviewRow>();
  for (const entry of entries) {
    const id = entry.id;
    const who = speakerIdentity(s, id);
    if (!who.reviewed || !who.group) continue;
    let row = rows.get(who.group);
    if (!row) {
      row = { group: who.group, first: entry, count: 0, protectedCount: 0, members: new Map() };
      rows.set(who.group, row);
    }
    row.count++;
    const member = row.members.get(who.key);
    if (member) member.count++;
    else row.members.set(who.key, { ...who, first: entry, count: 1 });
    if (s.settings.review_links?.[id] === undefined) row.anchor ??= id;
    const label = s.labels?.[id];
    if (label?.manual && label.reference && !label.group_reference) row.protectedCount++;
    else row.editable ??= entry;
  }
  return [...rows.values()].sort((a, b) => a.group - b.group);
}
