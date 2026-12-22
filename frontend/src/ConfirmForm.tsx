import { type ReactNode, useState } from 'react';
import Button from '@/elements/buttons/Button.tsx';
import PasswordInput from '@/elements/input/PasswordInput.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import { useAuth } from '@/providers/AuthProvider.tsx';
import type { Confirmation } from './api.ts';

/** Asks for a typed sentence and the password. The backend checks both. */
export default function ConfirmForm({
  phrase,
  label,
  color = 'red',
  disabled = false,
  loading,
  onConfirm,
  children,
}: {
  phrase: string;
  label: string;
  color?: string;
  disabled?: boolean;
  loading: boolean;
  onConfirm: (confirmation: Confirmation) => void;
  children?: ReactNode;
}) {
  const { user } = useAuth();
  const [typed, setTyped] = useState('');
  const [password, setPassword] = useState('');
  const isTyped = typed.trim().toLowerCase() === phrase;

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (isTyped && !disabled && !loading) onConfirm({ confirmation: typed, password });
      }}
    >
      <Stack>
        {children}
        <TextInput
          label={`Type "${phrase}" to confirm`}
          autoComplete='off'
          disabled={disabled}
          value={typed}
          onChange={(event) => setTyped(event.target.value)}
        />
        {user?.hasPassword && (
          <PasswordInput
            label='Your panel password'
            autoComplete='current-password'
            disabled={disabled}
            value={password}
            onChange={(event) => setPassword(event.target.value)}
          />
        )}
        <Group justify='flex-end'>
          <Button
            type='submit'
            color={color}
            loading={loading}
            disabled={disabled || !isTyped || (user?.hasPassword && !password)}
          >
            {label}
          </Button>
        </Group>
      </Stack>
    </form>
  );
}
