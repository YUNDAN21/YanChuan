import type { ReactNode } from 'react';
import { IconButton } from './IconButton';

export function InfoBar({ severity = 'error', children, action, onDismiss }: {
  severity?: 'error' | 'warning'; children: ReactNode; action?: ReactNode; onDismiss?: () => void;
}) {
  return <div className={`ui-info-bar ${severity}`} role={severity === 'error' ? 'alert' : 'status'}>
    {severity === 'error' && <i className="ui-glyph" aria-hidden="true"></i>}
    <span>{children}</span>
    {action}
    {onDismiss && <IconButton className="ui-info-dismiss" label="关闭提示" glyph="" onClick={onDismiss} />}
  </div>;
}
