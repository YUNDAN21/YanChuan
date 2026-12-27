import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { agents, createProfileDraft, profileTypeLabel, protocols, providers } from '../../protocol/apiProfilePreset';
import { backend_call } from '../../protocol/client';
import type { ApiProfile, Configuration, ModelOption } from '../../protocol/types';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { fetchProfileCatalog, profileError, usesLocalAgent } from '../../protocol/profileCatalog';

export interface ProfilesViewProps { configuration: Configuration; connected: boolean; onBack: () => void }

const presetGroups = [['服务商预设', providers], ['通用 API', protocols], ['本地 Agent', agents]] as const;

function optionLabel(option: ModelOption) {
  return option.label && option.label !== option.id ? option.label + ' · ' + option.id : option.id;
}

function ProfileFields({ profile, connected, address, update }: {
  profile: ApiProfile; connected: boolean; address: React.RefObject<HTMLInputElement | null>;
  update: (patch: Partial<ApiProfile>) => void;
}) {
  const revision = useRef(0);
  const input = useRef<HTMLInputElement>(null);
  const firstOption = useRef<HTMLButtonElement>(null);
  const [loading, setLoading] = useState(false);
  const [notice, setNotice] = useState('');
  const [resolved, setResolved] = useState('');
  const [defaultModel, setDefaultModel] = useState('');
  const [models, setModels] = useState<ModelOption[]>([]);
  const [filter, setFilter] = useState<string | null>(null);
  const [showSecret, setShowSecret] = useState(false);
  const agent = usesLocalAgent(profile);
  const suggestions = filter === null ? [] : models.filter(option =>
    optionLabel(option).toLowerCase().includes(filter.toLowerCase()));

  function resetCatalog() {
    revision.current++;
    setLoading(false);
    setNotice('');
    setResolved('');
    setDefaultModel('');
    setModels([]);
    setFilter(null);
  }

  async function loadCatalog(includeModels: boolean) {
    const request = ++revision.current;
    setLoading(true);
    setNotice(includeModels ? '正在获取模型列表…' : '正在读取命令行配置…');
    try {
      const catalog = await fetchProfileCatalog(profile, includeModels);
      if (request !== revision.current) return;
      setResolved(catalog.executable === profile.executable.trim() ? '' : catalog.executable);
      setDefaultModel(catalog.default_model);
      if (includeModels) {
        setModels(catalog.models);
        input.current?.focus();
        setFilter('');
      }
      setNotice(catalog.warning || (includeModels
        ? catalog.models.length ? '已获取 ' + catalog.models.length + ' 个模型' : '模型列表为空，可手动输入模型 ID。'
        : ''));
    } catch (failure) {
      if (request === revision.current) setNotice(profileError(failure, [profile]));
    } finally {
      if (request === revision.current) setLoading(false);
    }
  }

  useEffect(() => {
    setShowSecret(false);
  }, [profile.id, agent]);

  useEffect(() => {
    resetCatalog();
    if (connected && agent) void loadCatalog(false);
    return () => { revision.current++; };
  }, [connected, agent]);

  return <>
    {agent ? <>
      <label className="ft-settings-field">命令行程序路径
        <input className="ui-input" placeholder="留空自动查找" value={profile.executable} onChange={event => {
          resetCatalog(); update({ executable: event.currentTarget.value });
        }} />
      </label>
      {resolved && <p className="ft-settings-help">{resolved}</p>}
    </> : <>
      <label className="ft-settings-field">API 地址
        <input className="ui-input" ref={address} placeholder="https://…/v1" value={profile.base_url} onChange={event => {
          resetCatalog(); update({ base_url: event.currentTarget.value });
        }} />
      </label>
      <div className="ft-settings-field-row">
        <label className="ft-settings-field">API 密钥
          <input className="ui-input ft-settings-secret" type={showSecret ? 'text' : 'password'}
            autoComplete="off" spellCheck={false} value={profile.api_key} onChange={event => {
              resetCatalog(); update({ api_key: event.currentTarget.value });
            }} />
        </label>
        <IconButton
          label={showSecret ? '隐藏 API 密钥' : '显示 API 密钥'}
          glyph={showSecret ? '\uED1A' : '\uE7B3'}
          aria-pressed={showSecret}
          onClick={() => setShowSecret(current => !current)}
        />
      </div>
    </>}
    <div className="ft-settings-field-row">
      <div className="ft-settings-model-input" onBlur={event => {
        if (!event.currentTarget.contains(event.relatedTarget)) setFilter(null);
      }} onKeyDown={event => {
        if (event.key === 'Escape' && suggestions.length) {
          event.preventDefault();
          input.current?.focus();
          setFilter(null);
        }
      }}>
        <label className="ft-settings-field">模型
          <input ref={input} className="ui-input" value={profile.model}
            placeholder={agent ? defaultModel ? '默认 · ' + defaultModel : '留空使用命令行工具的默认模型' : '获取列表后选择，或手动输入模型 ID'}
            onFocus={() => setFilter('')} onChange={event => {
              const model = event.currentTarget.value;
              update({ model });
              setFilter(model);
            }} onKeyDown={event => {
              if (event.key === 'ArrowDown' && firstOption.current) {
                event.preventDefault();
                firstOption.current.focus();
              }
            }} />
        </label>
        {suggestions.length > 0 && <ul className="ft-settings-suggestions" aria-label="模型列表">
          {suggestions.map((model, index) => <li key={model.id}>
            <button className="ui-button" ref={index === 0 ? firstOption : undefined} onClick={() => {
              update({ model: model.id });
              input.current?.focus();
              setFilter(null);
            }}>{optionLabel(model)}</button>
          </li>)}
        </ul>}
      </div>
      <IconButton glyph="&#xE72C;" label="获取模型列表" disabled={!connected || loading} onClick={() => void loadCatalog(true)} />
    </div>
    {notice && <p className="ft-settings-help" role="status">{notice}</p>}
  </>;
}

export function ProfilesView({ configuration, connected, onBack }: ProfilesViewProps) {
  const [profiles, setProfiles] = useState(() => configuration.api_profiles.map(profile => ({
    ...profile,
    base_url: profile.base_url ?? '',
    api_key: profile.api_key ?? '',
    model: profile.model ?? '',
    protocol: profile.protocol ?? 'chat_completions',
    connection: profile.connection ?? 'http',
    executable: profile.executable ?? '',
  })));
  const [selectedId, setSelectedId] = useState(() =>
    profiles.find(profile => profile.id === configuration.selected_api_profile)?.id ?? profiles[0]?.id);
  const [choosing, setChoosing] = useState(!selectedId);
  const [removed, setRemoved] = useState<{ profile: ApiProfile; index: number } | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const focus = useRef<'name' | 'address' | 'new' | 'back' | null>(null);
  const name = useRef<HTMLInputElement>(null);
  const address = useRef<HTMLInputElement>(null);
  const newConnection = useRef<HTMLButtonElement>(null);
  const backToDetails = useRef<HTMLButtonElement>(null);
  const mounted = useRef(false);
  const draft = profiles.find(profile => profile.id === selectedId);

  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useLayoutEffect(() => {
    switch (focus.current) {
      case 'name': name.current?.focus(); name.current?.select(); break;
      case 'address': address.current?.focus(); break;
      case 'new': newConnection.current?.focus(); break;
      case 'back': backToDetails.current?.focus(); break;
    }
    focus.current = null;
  });

  function select(id: string) {
    setSelectedId(id);
    setChoosing(false);
    setError('');
  }

  function add(profile: ApiProfile) {
    setProfiles(current => [...current, profile]);
    setRemoved(null);
    select(profile.id);
  }

  function undoRemove() {
    if (!removed) return;
    const { profile, index } = removed;
    setProfiles(current => {
      if (current.some(item => item.id === profile.id)) return current;
      const next = [...current];
      next.splice(Math.min(index, next.length), 0, profile);
      return next;
    });
    setRemoved(null);
    select(profile.id);
  }

  function update(id: string, patch: Partial<ApiProfile>) {
    setProfiles(current => current.map(profile => profile.id === id ? { ...profile, ...patch } : profile));
  }

  async function save() {
    if (!connected || choosing || saving || !draft) return;
    const missing = profiles.find(profile => !usesLocalAgent(profile) && !profile.base_url.trim());
    if (missing) {
      select(missing.id);
      setError('请填写这条连接的 API 地址。');
      if (missing.id === selectedId) address.current?.focus();
      else focus.current = 'address';
      return;
    }
    setError('');
    setSaving(true);
    try {
      await backend_call('profiles.save', {
        profiles: profiles.map(profile => ({ ...profile, executable: profile.executable.trim() })), selected_id: draft.id,
      });
      if (mounted.current) onBack();
    } catch (failure) {
      if (mounted.current) setError(profileError(failure, profiles));
    } finally {
      if (mounted.current) setSaving(false);
    }
  }

  return <section className="ft-settings-view ft-settings-profiles" aria-label="API 配置">
    <fieldset className="ft-settings-profile-layout" disabled={saving}>
      <div className="ft-settings-list">
        <button ref={newConnection} className="ui-button ft-settings-new" onClick={() => {
          focus.current = 'back'; setChoosing(true); setError('');
        }}><i className="ui-glyph" aria-hidden="true">&#xE710;</i>新建连接</button>
        <nav aria-label="已配置的 AI 连接">
          {profiles.map(profile => <button className="ui-button" key={profile.id}
            aria-current={profile.id === selectedId && !choosing ? 'true' : undefined} onClick={() => select(profile.id)}>
            {profile.name.trim() ? profile.name : '未命名连接'}
          </button>)}
        </nav>
      </div>
      <div className="ft-settings-profile-editor">
        {choosing || !draft ? <>
          <header><h2>新建连接</h2>
            <button ref={backToDetails} className="ui-button ui-icon-button" aria-label="返回连接配置" title="返回连接配置"
              disabled={!draft} onClick={() => {
              if (draft) { focus.current = 'new'; select(draft.id); }
            }}><i className="ui-glyph" aria-hidden="true">&#xE72B;</i></button>
          </header>
          {presetGroups.map(([label, presets]) => <section key={label} className="ft-settings-preset-group">
            <h3>{label}</h3>
            <div>{presets.map(preset => <button className="ui-button" key={preset.name} onClick={() => {
              focus.current = 'name'; add(createProfileDraft(preset));
            }}>{preset.name}</button>)}</div>
          </section>)}
        </> : <>
          <header><h2>{profileTypeLabel(draft)}</h2>
            <IconButton label="复制连接" glyph="&#xE8C8;" onClick={() => add({
              ...draft, id: crypto.randomUUID().replace(/-/g, ''), name: draft.name + ' 副本',
            })} />
            <IconButton label="删除连接" glyph="&#xE74D;" disabled={profiles.length <= 1} onClick={() => {
              const index = profiles.indexOf(draft);
              const remaining = profiles.filter(profile => profile.id !== draft.id);
              if (!remaining.length) return;
              setRemoved({ profile: draft, index });
              setProfiles(remaining);
              select(remaining[Math.min(index, remaining.length - 1)].id);
            }} />
          </header>
          <label className="ft-settings-field">配置名称
            <input ref={name} className="ui-input" value={draft.name} onChange={event => update(draft.id, { name: event.currentTarget.value })} />
          </label>
          <ProfileFields key={draft.id} profile={draft} connected={connected} address={address} update={patch => update(draft.id, patch)} />
        </>}
      </div>
    </fieldset>
    {removed && <InfoBar severity="warning" onDismiss={() => setRemoved(null)} action={
      <button type="button" className="ui-button" disabled={saving} onClick={undoRemove}>撤销</button>
    }>已从待保存列表移除「{removed.profile.name.trim() || '未命名连接'}」，点「保存并使用」才会生效，点「取消」可放弃全部修改。</InfoBar>}
    {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
    <div className="ft-settings-editor-footer">
      <button className="ui-button" disabled={saving} onClick={onBack}>取消</button>
      <button className="ui-button accent" disabled={!connected || choosing || !draft || saving} onClick={() => void save()}>保存并使用</button>
    </div>
  </section>;
}
