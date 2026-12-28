export const projectUrl = 'https://github.com/YUNDAN21/YanChuan';
export const latestApi = 'https://api.github.com/repos/YUNDAN21/YanChuan/releases/latest';
export const day = 24 * 60 * 60 * 1000;

export interface UpdatePreferences {
  automatic: boolean;
  highlights: boolean;
  installed: string;
  attempted: number;
  checked: number;
  latest: string;
  dismissed: string;
}

const key = 'yanchuan.desktop.updates';
const versionPattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([a-zA-Z0-9.-]+))?(?:\+[a-zA-Z0-9.-]+)?$/;
function versionParts(value: unknown) {
  if (typeof value !== 'string' || value.length > 96) return null;
  const match = versionPattern.exec(value);
  if (!match || !match.slice(1, 4).every(n => Number.isSafeInteger(Number(n)))) return null;
  return match;
}

// Releases/latest is restricted to stable tags. A stable release supersedes its own RC.
export function isNewer(latest: string, current: string) {
  const target = versionParts(latest), local = versionParts(current);
  if (!target || !local) return false;
  for (let i = 1; i <= 3; i++) {
    const diff = Number(target[i]) - Number(local[i]);
    if (diff) return diff > 0;
  }
  return Boolean(local[4] && !target[4]);
}

function stable(value: unknown): value is string {
  const match = versionParts(value);
  return Boolean(match && !match[4] && !match[0].includes('+'));
}

export function releaseUrl(version: string) {
  return projectUrl + (stable(version) ? '/releases/tag/v' + version : '/releases');
}

export function parseRelease(data: unknown) {
  const record = data as { tag_name?: unknown; draft?: unknown; prerelease?: unknown };
  const version = typeof record?.tag_name === 'string' && record.tag_name.startsWith('v')
    ? record.tag_name.slice(1) : '';
  if (!stable(version) || record.draft !== false || record.prerelease !== false) {
    throw new Error('无法识别正式版信息，请前往 GitHub 查看。');
  }
  return version;
}

export async function checkRelease(signal: AbortSignal, request: typeof fetch = fetch) {
  let response: Response;
  try {
    response = await request(latestApi, {
      signal, credentials: 'omit', cache: 'no-store', redirect: 'error', referrerPolicy: 'no-referrer',
    });
  } catch {
    throw new Error(signal.aborted ? '检查超时，请稍后重试。' : '无法连接 GitHub，请检查网络后重试。');
  }
  if (response.status === 403 || response.status === 429) throw new Error('GitHub 暂时限制请求，请稍后重试。');
  if (!response.ok) throw new Error('暂时无法获取版本信息，请稍后重试。');
  const data = await response.json().catch(() => null);
  return parseRelease(data);
}

export function readPreferences(now = Date.now()): UpdatePreferences {
  let value: Partial<UpdatePreferences> = {};
  try { value = JSON.parse(localStorage.getItem(key) ?? '{}') ?? {}; } catch { /* Optional local storage. */ }
  const time = (v: unknown) => typeof v === 'number' && v > 0 && v <= now ? v : 0;
  const latest = stable(value.latest) ? value.latest : '';
  return {
    automatic: value.automatic === true, highlights: value.highlights !== false,
    installed: versionParts(value.installed) ? value.installed! : '',
    attempted: time(value.attempted), checked: latest ? time(value.checked) : 0, latest,
    dismissed: stable(value.dismissed) ? value.dismissed : '',
  };
}

export function savePreferences(prefs: UpdatePreferences) {
  try { localStorage.setItem(key, JSON.stringify(prefs)); return true; }
  catch { return false; }
}

export function untilCheck(attempted: number, now = Date.now()) {
  if (!attempted || attempted > now) return 0;
  return Math.max(0, attempted + day - now);
}

export function currentNotes(changelog: string, version: string) {
  const sections = changelog.replace(/\r/g, '').split(/^## v/m).slice(1);
  const section = sections.find(text => text.split(/[\s—]/, 1)[0] === version);
  return section?.split('\n').slice(1).join('\n').trim() ?? '';
}
