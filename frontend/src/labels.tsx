import { faBan } from '@fortawesome/free-solid-svg-icons';
import { useQueryClient } from '@tanstack/react-query';
import { type ReactNode, useState } from 'react';
import { httpErrorToHuman } from '@/api/axios.ts';
import Badge from '@/elements/data-display/Badge.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Text from '@/elements/typography/Text.tsx';
import { useToast } from '@/providers/ToastProvider.tsx';
import {
  type ChunkPosition,
  chunksKey,
  type Dimension,
  type Family,
  type Place,
  type StoredChunk,
  type Verdict,
} from './api.ts';

export const dimensions: Record<Dimension, string> = { overworld: 'Overworld', nether: 'Nether', end: 'End' };

export const families: Record<Family, string> = {
  load: 'Loading failed',
  read: 'Reading failed',
  content: 'Incomplete data',
  save: 'Saving failed',
  generation: 'Generation failed',
  rewritten: 'Rewritten by the server',
  unknown: 'Other error',
  scan: 'Found by a scan',
};

export const verdicts: Record<Verdict, { label: string; color: string }> = {
  corrupted: { label: 'Suspected corruption', color: 'red' },
  generation_failed: { label: 'Generation failed', color: 'orange' },
  mod_related: { label: 'Likely a mod', color: 'violet' },
  not_on_disk: { label: 'Not on disk', color: 'gray' },
  unsupported: { label: 'Not supported', color: 'gray' },
  healthy: { label: 'Healthy', color: 'green' },
};

export const storages: Record<StoredChunk['storage'], string> = {
  region: 'Terrain',
  entities: 'Entities',
  poi: 'Points of interest',
};

export const toOptions = (labels: Record<string, string>) =>
  Object.entries(labels).map(([value, label]) => ({ value, label }));

export function VerdictBadge({ verdict }: { verdict: Verdict | null }) {
  const { label, color } = verdict ? verdicts[verdict] : { label: 'Not inspected', color: 'gray' };

  return (
    <Badge color={color} variant={verdict ? undefined : 'outline'}>
      {label}
    </Badge>
  );
}

export function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className='flex flex-wrap justify-between gap-x-4 gap-y-1'>
      <Text c='dimmed'>{label}</Text>
      <Text component='div' className='text-right break-words min-w-0'>
        {children}
      </Text>
    </div>
  );
}

/** Reasons why a change is not possible right now. */
export function Blockers({ blockers }: { blockers: string[] }) {
  if (blockers.length === 0) return null;

  return (
    <Alert color='yellow' icon={faBan} title='This is not possible right now'>
      {blockers.map((blocker) => (
        <div key={blocker}>{blocker}</div>
      ))}
    </Alert>
  );
}

export function chunkLink({ server, world, dimension }: Place, { x, z }: ChunkPosition): string {
  const query = new URLSearchParams({ world, dimension, x: x.toString(), z: z.toString() });

  return `/admin/chunks/servers/${server}?${query}`;
}

/** Reads "-98, 412", with any separator between the numbers. */
export function parseCoordinates(text: string): ChunkPosition | null {
  const match = /^\s*(-?\d{1,8})(?:\s*[,;]\s*|\s+)(-?\d{1,8})\s*$/.exec(text);

  return match && { x: Number(match[1]), z: Number(match[2]) };
}

/** Runs an action, reports its error, and refreshes everything about chunks afterwards. */
export function useAction() {
  const queryClient = useQueryClient();
  const { addToast } = useToast();
  const [running, setRunning] = useState<string | null>(null);

  const run = async (name: string, action: () => Promise<void>, success?: string): Promise<boolean> => {
    setRunning(name);
    try {
      await action();
      if (success) addToast(success, 'success');
      return true;
    } catch (error) {
      addToast(httpErrorToHuman(error), 'error');
      return false;
    } finally {
      await queryClient.invalidateQueries({ queryKey: chunksKey });
      setRunning(null);
    }
  };

  return { run, running };
}
