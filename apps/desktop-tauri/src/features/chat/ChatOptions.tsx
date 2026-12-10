import { useEffect, useId, useRef, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { ApiProfile, Configuration, ModelOption } from '../../protocol/types';
import { Flyout } from '../../ui/Flyout';
import { IconButton } from '../../ui/IconButton';
import { efforts, isAgent, optionsLabel, selectedProfile } from './chatLogic';
import { fetchProfileCatalog, profileError } from '../../protocol/profileCatalog';

type Choice = ModelOption & { profile: ApiProfile };

function uniqueModels(choices: Choice[]) {
  const ids = new Set<string>();
  return choices.filter(choice => {
    if (ids.has(choice.id)) return false;
    ids.add(choice.id);
    return true;
  });
}

function modelLabel({ id, label }: ModelOption) {
  return label && label !== id ? `${label} · ${id}` : id;
}

export function ChatOptions({ configuration, connected }: { configuration: Configuration; connected: boolean }) {
  const { label, title } = optionsLabel(configuration);
  return <Flyout key={String(connected)} label="选择模型与思考强度" placement="top" className="ft-chat-options"
    trigger={<><i className="ui-glyph" aria-hidden="true">&#xE9D9;</i><span className="ft-chat-options-label" title={title}>{label}</span><i className="ui-glyph" aria-hidden="true">&#xE70D;</i></>}>
    {close => <ModelPicker configuration={configuration} close={close} />}
  </Flyout>;
}

function ModelPicker({ configuration, close }: { configuration: Configuration; close: () => void }) {
  const profiles = configuration.api_profiles;
  const current = selectedProfile(configuration) ?? profiles[0];
  const showConnection = profiles.some(isAgent);
  const [profile, setProfile] = useState(current);
  const [model, setModel] = useState(configuration.chat_model?.trim() ? configuration.chat_model : current?.model ?? '');
  const [effort, setEffort] = useState(configuration.chat_reasoning_effort ?? 'default');
  const [catalog, setCatalog] = useState<Awaited<ReturnType<typeof fetchProfileCatalog>>>();
  const [notice, setNotice] = useState('');
  const [fetching, setFetching] = useState(false);
  const [saving, setSaving] = useState(false);
  const [query, setQuery] = useState<string>();
  const [active, setActive] = useState(-1);
  const input = useRef<HTMLInputElement>(null);
  const revision = useRef(0);
  const listId = useId();
  const activeEffort = efforts.some(([id]) => id === effort && (profile?.connection !== 'agy' || id !== 'none')) ? effort : 'default';
  const configuredModels = [current, ...profiles.filter(profile => profile.id !== current?.id)]
    .flatMap(item => item?.model?.trim() && (!showConnection || item.id === profile?.id)
      ? [{ id: item.model, label: item.model, profile: item }] : []);
  const fetchedModels = profile ? catalog?.models.map(option => ({ ...option, profile })) ?? [] : [];
  const choices = uniqueModels([...fetchedModels, ...configuredModels]);
  const visible = query === undefined ? [] : choices.filter(choice => modelLabel(choice).toLowerCase().includes(query.toLowerCase()));

  useEffect(() => {
    if (isAgent(current)) void load(current, false);
    return () => { revision.current++; };
    // Start a catalog read for the connection captured when the flyout opens.
  }, []);

  async function load(requestedProfile: ApiProfile | undefined, includeModels: boolean) {
    if (!requestedProfile) { setNotice('请先在左侧配置 API。'); return; }
    const requested = ++revision.current;
    setFetching(true);
    setNotice(includeModels ? '正在获取模型…' : '正在读取 CLI 配置…');
    try {
      const result = await fetchProfileCatalog(requestedProfile, includeModels);
      if (requested !== revision.current) return;
      setCatalog(result);
      setNotice(result.warning || (includeModels && !result.models.length ? '列表为空，可手动输入模型。' : ''));
      if (includeModels) { input.current?.focus(); setQuery(''); setActive(-1); }
    } catch (error) {
      if (requested === revision.current) setNotice(profileError(error, profiles));
    } finally {
      if (requested === revision.current) setFetching(false);
    }
  }

  function selectConnection(id: string) {
    const next = profiles.find(item => item.id === id);
    if (!next || id === profile?.id) return;
    revision.current++;
    setProfile(next);
    setModel(next.model ?? '');
    setEffort(activeEffort === 'none' && next.connection === 'agy' ? 'default' : activeEffort);
    setQuery(undefined);
    setCatalog(undefined);
    setNotice('');
    setFetching(false);
    if (isAgent(next)) void load(next, false);
  }

  function choose(choice: Choice) {
    if (choice.profile.id !== profile?.id) selectConnection(choice.profile.id);
    setModel(choice.id);
    setQuery(undefined);
  }

  async function save() {
    if (saving) return;
    if (!profile) { setNotice('请先在左侧配置 API。'); return; }
    if (!isAgent(profile) && !model.trim()) { setNotice('请选择或输入模型。'); return; }
    const requested = ++revision.current;
    setSaving(true);
    setFetching(false);
    setNotice('');
    try {
      await backend_call('chat.configure', { api_profile_id: profile.id, model: model.trim(), reasoning_effort: activeEffort });
      if (requested === revision.current) close();
    } catch (error) {
      if (requested === revision.current) setNotice(profileError(error, profiles));
    } finally {
      if (requested === revision.current) setSaving(false);
    }
  }

  const placeholder = isAgent(profile)
    ? catalog?.default_model ? `默认 · ${catalog.default_model}` : '留空使用 CLI 默认模型'
    : '选择或输入模型';

  return <div className="ft-chat-options-form">
    {showConnection && <label>连接<select className="ui-select" value={profile?.id ?? ''} disabled={saving} onChange={event => selectConnection(event.target.value)}>
      {profiles.map(profile => <option key={profile.id} value={profile.id}>{profile.name}</option>)}
    </select></label>}
    <div className="ft-chat-model-row">
      <label>模型<input ref={input} className="ui-input" role="combobox" autoComplete="off" aria-autocomplete="list"
        aria-expanded={visible.length > 0} aria-controls={visible.length ? listId : undefined}
        aria-activedescendant={visible[active] ? `${listId}-${active}` : undefined}
        value={model} placeholder={placeholder} title={catalog?.executable || undefined} disabled={saving}
        onFocus={() => { setQuery(''); setActive(-1); }} onBlur={() => setQuery(undefined)}
        onChange={event => { setModel(event.target.value); setQuery(event.target.value); setActive(-1); }}
        onKeyDown={event => {
          if (event.key === 'Escape' && visible.length) { event.preventDefault(); setQuery(undefined); }
          if (event.key === 'Enter' && visible[active]) { event.preventDefault(); choose(visible[active]); }
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            if (query === undefined) { setQuery(''); setActive(event.key === 'ArrowDown' ? 0 : choices.length - 1); }
            else if (visible.length) setActive(event.key === 'ArrowDown' ? Math.min(active + 1, visible.length - 1) : active < 0 ? visible.length - 1 : Math.max(0, active - 1));
          }
        }} />
      </label>
      <IconButton label="获取模型列表" glyph="" disabled={fetching || saving} onClick={() => void load(profile, true)} />
    </div>
    {visible.length > 0 && <ul id={listId} role="listbox" aria-label="模型" className="ft-chat-model-choices">
      {visible.map((choice, index) => <li key={choice.id} id={`${listId}-${index}`} role="option" aria-selected={index === active}
        ref={element => { if (index === active) element?.scrollIntoView({ block: 'nearest' }); }}
        onPointerDown={event => event.preventDefault()} onClick={() => choose(choice)}>{modelLabel(choice)}</li>)}
    </ul>}
    <label>思考强度<select className="ui-select" value={activeEffort} disabled={saving} onChange={event => setEffort(event.target.value)}>
      {efforts.filter(([id]) => profile?.connection !== 'agy' || id !== 'none').map(([id, label]) => <option value={id} key={id}>{label}</option>)}
    </select></label>
    {notice && <div className="ft-chat-options-notice" role="status">{notice}</div>}
    <div className="ft-chat-options-footer"><small>应用于下一次提问</small><IconButton label="应用模型与思考强度" glyph="" disabled={saving} onClick={() => void save()} /></div>
  </div>;
}
