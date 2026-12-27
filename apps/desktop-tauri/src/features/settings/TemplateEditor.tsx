import { useEffect, useState } from 'react';
import { backend_call } from '../../protocol/client';
import type { Configuration, PromptTemplate } from '../../protocol/types';
import { IconButton } from '../../ui/IconButton';
import { InfoBar } from '../../ui/InfoBar';
import { Modal } from '../../ui/Modal';
import { defaultTemplateBody, errorMessage } from './settingsOperations';

export function TemplateEditor({ configuration, connected, onClose }: {
  configuration: Configuration; connected: boolean; onClose: () => void;
}) {
  const [templates, setTemplates] = useState(() => configuration.prompt_templates.map(template => ({ ...template })));
  const [selectedId, setSelectedId] = useState(() =>
    templates.find(template => template.id === configuration.selected_prompt_template)?.id ?? templates[0]?.id);
  const [defaults, setDefaults] = useState<PromptTemplate[]>([]);
  const [loading, setLoading] = useState(connected);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const draft = templates.find(template => template.id === selectedId);
  const disabled = !connected || loading || saving;

  useEffect(() => {
    if (!connected) { setLoading(false); return; }
    let current = true;
    setLoading(true);
    setError('');
    void backend_call('templates.defaults').then(items => {
      if (current) setDefaults(items);
    }).catch(failure => {
      if (current) setError(errorMessage(failure));
    }).finally(() => {
      if (current) setLoading(false);
    });
    return () => { current = false; };
  }, [connected]);

  function update(patch: Partial<PromptTemplate>) {
    setTemplates(items => items.map(item => item.id === selectedId ? { ...item, ...patch } : item));
  }

  function add(template: Omit<PromptTemplate, 'id'>) {
    const item = { ...template, id: crypto.randomUUID().replace(/-/g, '') };
    setTemplates(items => [...items, item]);
    setSelectedId(item.id);
  }

  function remove() {
    if (templates.length <= 1) { setError('至少保留一个模板'); return; }
    const next = templates.filter(template => template.id !== selectedId);
    setTemplates(next);
    setSelectedId(next[0].id);
  }

  async function save() {
    if (disabled || !draft) return;
    setSaving(true);
    setError('');
    try {
      await backend_call('templates.save', { templates, selected_id: draft.id });
      onClose();
    } catch (failure) {
      setError(errorMessage(failure));
    } finally { setSaving(false); }
  }

  return <Modal title="提示词模板" className="ft-settings-template-modal" busy={saving} backdropClose={false} onClose={() => { if (!saving) onClose(); }}
    footer={<>
      <button type="button" className="ui-button accent" disabled={disabled || !draft} onClick={() => void save()}>保存并使用</button>
      <button type="button" className="ui-button" data-modal-close disabled={saving} onClick={onClose}>取消</button>
    </>}>
    <div className="ft-settings-modal-body">
      {loading && <p className="ft-settings-help" role="status"><span className="spinner" />正在读取模板…</p>}
      <div className="ft-settings-template-layout">
        <nav className="ft-settings-list" data-modal-tablist aria-label="提示词模板">
          {templates.map(template => <button key={template.id} className="ui-button"
            aria-current={template.id === selectedId ? 'true' : undefined} disabled={saving}
            onClick={() => setSelectedId(template.id)}>{template.name}</button>)}
        </nav>
        <fieldset className="ft-settings-fields" disabled={disabled}>
          {draft && <>
            <label className="ft-settings-field">模板名称
              <input className="ui-input" value={draft.name} onChange={event => update({ name: event.currentTarget.value })} />
            </label>
            <label className="ft-settings-field">总结提示词
              <textarea className="ui-textarea" value={draft.prompt} onChange={event => update({ prompt: event.currentTarget.value })} />
            </label>
          </>}
          <div className="ft-settings-inline">
            <IconButton label="新建" glyph="&#xE710;" disabled={!defaults.length} onClick={() => add({ name: '新模板', prompt: defaultTemplateBody(defaults) })} />
            <IconButton label="复制" glyph="&#xE8C8;" disabled={!draft} onClick={() => {
              if (draft) add({ name: draft.name + ' 副本', prompt: draft.prompt });
            }} />
            <IconButton label="删除" glyph="&#xE74D;" disabled={!draft} onClick={remove} />
            <IconButton label="恢复正文" glyph="&#xE777;" disabled={!draft || !defaults.length}
              onClick={() => update({ prompt: defaultTemplateBody(defaults, selectedId) })} />
          </div>
        </fieldset>
      </div>
      {error && <InfoBar onDismiss={() => setError('')}>{error}</InfoBar>}
    </div>
  </Modal>;
}
