import type { ComponentPropsWithoutRef } from 'react';

type Props = Omit<ComponentPropsWithoutRef<'button'>, 'title' | 'aria-label'> & { label: string; glyph: string };

export function IconButton({ label, glyph, className = '', type = 'button', ...props }: Props) {
  return <button {...props} type={type} className={`ui-button ui-icon-button ${className}`} title={label} aria-label={label}>
    <i className="ui-glyph" aria-hidden="true">{glyph}</i>
  </button>;
}
