import { useEffect, useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Button from '@/elements/buttons/Button.tsx';
import NumberInput from '@/elements/input/NumberInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import { useResource } from '@/plugins/resource/useResource.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import { chunksKey, getSettings, type Settings, updateSettings } from './api.ts';

function SettingsForm({ initial }: { initial: Settings }) {
  const { addToast } = useToast();
  const [settings, setSettings] = useState(initial);
  const [saving, setSaving] = useState(false);

  useEffect(() => setSettings(initial), [initial]);

  const change = (key: keyof Settings) => (value: number | string) =>
    setSettings((current) => ({ ...current, [key]: Number(value) || 0 }));

  const save = () => {
    setSaving(true);
    updateSettings(settings)
      .then((saved) => {
        setSettings(saved);
        addToast('Settings saved.', 'success');
      })
      .catch((error) => addToast(httpErrorToHuman(error), 'error'))
      .finally(() => setSaving(false));
  };

  return (
    <Stack>
      <NumberInput
        label='Seconds between log checks'
        description='How often the logs of monitored servers are read.'
        min={15}
        max={3600}
        value={settings.check_interval}
        onChange={change('check_interval')}
      />
      <NumberInput
        label='Days to keep resolved problems'
        description='Open and ignored problems are kept until their server is deleted.'
        min={1}
        max={3650}
        value={settings.keep_resolved_days}
        onChange={change('keep_resolved_days')}
      />
      <NumberInput
        label='Files a scan reads at a time'
        description='More is faster, but puts more load on the node.'
        min={1}
        max={16}
        value={settings.parallel_reads}
        onChange={change('parallel_reads')}
      />
      <NumberInput
        label='Largest chunk to unpack'
        description="Protects the panel's memory from damaged files."
        min={8}
        max={256}
        suffix=' MiB'
        value={settings.max_chunk_size}
        onChange={change('max_chunk_size')}
      />
      <Group>
        <Button onClick={save} loading={saving}>
          Save
        </Button>
      </Group>
    </Stack>
  );
}

export default function ChunkManagerSettings() {
  const resource = useResource({ queryKey: [...chunksKey, 'settings'], queryFn: getSettings });

  return <ResourceView resource={resource}>{(settings) => <SettingsForm initial={settings} />}</ResourceView>;
}
