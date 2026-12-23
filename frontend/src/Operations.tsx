import { faClockRotateLeft } from '@fortawesome/free-solid-svg-icons';
import { useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import Button from '@/elements/buttons/Button.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Progress from '@/elements/feedback/Progress.tsx';
import Checkbox from '@/elements/input/Checkbox.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import { Modal } from '@/elements/modals/Modal.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString } from '@/lib/format/size.ts';
import { usePollingResource } from '@/plugins/resource/usePollingResource.ts';
import { useResource } from '@/plugins/resource/useResource.ts';
import {
  type ChunkPosition,
  chunksKey,
  type Confirmation,
  deleteBackup,
  getOperations,
  getRestorePreview,
  type Operation,
  type Place,
  resolveOperation,
  restoreChunks,
} from './api.ts';
import ConfirmForm from './ConfirmForm.tsx';
import { Blockers, chunkLink, dimensions, useAction } from './labels.tsx';
import RegenerationView from './Regeneration.tsx';

const statuses: Record<Operation['status'], { label: string; color: string }> = {
  running: { label: 'Running', color: 'blue' },
  done: { label: 'Done', color: 'green' },
  failed: { label: 'Failed', color: 'red' },
  kept: { label: 'Kept as it was', color: 'gray' },
  interrupted: { label: 'Needs a decision', color: 'orange' },
  rolled_back: { label: 'Undone', color: 'gray' },
};

const steps: Record<Operation['step'], string> = {
  locking: 'Locking the server',
  backing_up: 'Backing up',
  swapping: 'Changing files',
  verifying: 'Checking the result',
  unlocking: 'Unlocking the server',
};

const MAX_LINKS = 12;
/** The backup and the original on the server, and the backup in the panel. */
const COPIES = 3;

type Action = 'restore' | 'regenerate' | 'undo' | 'keep' | 'delete-backup';

const name = ({ x, z }: ChunkPosition) => `${x}, ${z}`;

function RestoreContent({ operation, onClose }: { operation: Operation; onClose: () => void }) {
  const { run, running } = useAction();
  const [left, setLeft] = useState<string[]>([]);
  const [isConfirmed, setConfirmed] = useState(false);
  const chunks = operation.chunks.filter((chunk) => !left.includes(name(chunk)));
  const resource = useResource({
    queryKey: [...chunksKey, 'restore', operation.uuid, chunks],
    queryFn: () => getRestorePreview(operation.uuid, chunks),
    enabled: chunks.length > 0,
    silent: true,
  });

  return (
    <Stack>
      {operation.chunks.length > 1 && (
        <div className='flex flex-wrap gap-x-6 gap-y-2 max-h-40 overflow-auto'>
          {operation.chunks.map((chunk) => (
            <Checkbox
              key={name(chunk)}
              label={name(chunk)}
              checked={!left.includes(name(chunk))}
              onChange={(event) => {
                const isChosen = event.target.checked;
                setConfirmed(false);
                setLeft((current) =>
                  isChosen ? current.filter((other) => other !== name(chunk)) : [...current, name(chunk)],
                );
              }}
            />
          ))}
        </div>
      )}
      {chunks.length === 0 ? (
        <Text>Choose at least one chunk.</Text>
      ) : (
        <ResourceView resource={resource}>
          {(preview) => {
            const replaced = preview.chunks.filter((chunk) => chunk.is_replaced);

            return (
              <Stack>
                <Text>
                  {preview.is_exact
                    ? 'Nothing changed these files since then, so each becomes exactly what it was.'
                    : 'Only these chunks are put back. Everything else in the same files stays as it is now.'}
                </Text>
                <Blockers blockers={preview.blockers} />
                <div>
                  <Text fw={600}>Files</Text>
                  {preview.files.map(({ file }) => (
                    <Text key={file} size='sm' className='break-all'>
                      {file}
                    </Text>
                  ))}
                </div>
                {replaced.map(({ chunk, warnings }) => (
                  <Text key={name(chunk)} size='sm' c='yellow'>
                    {name(chunk)} exists again and is replaced. {warnings.join(' ')}
                  </Text>
                ))}
                <ConfirmForm
                  phrase={preview.confirmation}
                  label='Restore'
                  color='blue'
                  disabled={preview.blockers.length > 0 || (replaced.length > 0 && !isConfirmed)}
                  loading={running !== null}
                  onConfirm={(confirmation) =>
                    void run(
                      'restore',
                      () => restoreChunks(operation.uuid, chunks, preview, isConfirmed, confirmation),
                      'Restore started.',
                    ).then((isStarted) => isStarted && onClose())
                  }
                >
                  {replaced.length > 0 && (
                    <Checkbox
                      label='Replace what is stored for these chunks now'
                      description='It is backed up first, so this can be reversed as well.'
                      checked={isConfirmed}
                      onChange={(event) => setConfirmed(event.target.checked)}
                    />
                  )}
                </ConfirmForm>
              </Stack>
            );
          }}
        </ResourceView>
      )}
    </Stack>
  );
}

type Decision = Exclude<Action, 'restore' | 'regenerate'>;

const decisions: Record<Decision, { title: string; phrase: string; label: string; text: string; success: string }> = {
  undo: {
    title: 'Put every file back',
    phrase: 'undo',
    label: 'Undo',
    text: 'Every file becomes what it was before this change, and the server can be started again.',
    success: 'Undoing the change.',
  },
  keep: {
    title: 'Keep the files as they are',
    phrase: 'keep',
    label: 'Keep',
    text: 'No file is changed, and the server can be started again. Some files may have been changed already and others not. If the backup is complete, the chunks can still be restored later.',
    success: 'Unlocking the server.',
  },
  'delete-backup': {
    title: 'Delete the backup',
    phrase: 'delete backup',
    label: 'Delete backup',
    text: 'Every copy is deleted, on the server and in the panel. These chunks cannot be restored afterwards.',
    success: 'Backup deleted.',
  },
};

function titleOf(action: Action): string {
  if (action === 'restore') return 'Restore chunks';
  if (action === 'regenerate') return 'Generate the chunks again';

  return decisions[action].title;
}

function DecisionContent({
  operation,
  action,
  onClose,
}: {
  operation: Operation;
  action: Decision;
  onClose: () => void;
}) {
  const { run, running } = useAction();
  const { phrase, label, text, success } = decisions[action];
  const decide = (confirmation: Confirmation) =>
    action === 'delete-backup'
      ? deleteBackup(operation.uuid, confirmation)
      : resolveOperation(operation.uuid, action, confirmation);

  return (
    <ConfirmForm
      phrase={phrase}
      label={label}
      color={action === 'undo' ? 'blue' : 'red'}
      loading={running !== null}
      onConfirm={(confirmation) =>
        void run(action, () => decide(confirmation), success).then((isDone) => isDone && onClose())
      }
    >
      <Text>{text}</Text>
    </ConfirmForm>
  );
}

function OperationRow({
  operation,
  withServer,
  onAct,
}: {
  operation: Operation;
  withServer: boolean;
  onAct: (action: Action) => void;
}) {
  const { server, chunks, status, step, files, files_done, returned } = operation;
  const { label, color } = statuses[status];
  const isFinishing = step === 'unlocking';
  const size = files.reduce((total, file) => total + file.size, 0);

  return (
    <div className='min-w-0'>
      <div className='flex flex-wrap items-center gap-2'>
        <Text fw={600}>
          {operation.kind === 'delete' ? 'Deletion' : 'Restore'} of {chunks.length}{' '}
          {chunks.length === 1 ? 'chunk' : 'chunks'}
        </Text>
        <Badge color={color}>{label}</Badge>
        <Text size='sm' c='dimmed' component='div'>
          {withServer && `${server.name}, `}
          {operation.world}, {dimensions[operation.dimension]}, by {operation.created_by},{' '}
          <FormattedTimestamp timestamp={operation.created} />
        </Text>
      </div>
      <Text size='sm' component='div' className='flex flex-wrap gap-x-3'>
        {chunks.slice(0, MAX_LINKS).map((chunk) =>
          server.uuid ? (
            <TableLink
              key={name(chunk)}
              to={chunkLink({ server: server.uuid, world: operation.world, dimension: operation.dimension }, chunk)}
            >
              {name(chunk)}
            </TableLink>
          ) : (
            <span key={name(chunk)}>{name(chunk)}</span>
          ),
        )}
        {chunks.length > MAX_LINKS && <span>and {chunks.length - MAX_LINKS} more</span>}
      </Text>
      {status === 'running' && (
        <div className='my-2'>
          <Text size='sm' mb={4}>
            {steps[step]}
          </Text>
          <Progress
            indeterminate={step !== 'backing_up' && step !== 'swapping'}
            value={(files_done / Math.max(files.length, 1)) * 100}
          />
        </div>
      )}
      {operation.error && (
        <Text size='sm' c={status === 'interrupted' ? 'orange' : status === 'kept' ? 'dimmed' : 'red'}>
          {operation.error}
        </Text>
      )}
      {status === 'interrupted' && (
        <Text size='sm'>The server cannot be started until a superuser decides what happens with the files.</Text>
      )}
      {operation.kind === 'delete' && returned > 0 && (
        <Text size='sm' c='yellow'>
          {operation.returned_known > 0
            ? 'The same errors came back afterwards, so the stored data was not the only cause. A mod or data pack that fails while it generates the chunk is likely.'
            : 'There are new errors about these chunks since then.'}
        </Text>
      )}
      <Group gap='xs' mt='xs'>
        {operation.kind === 'delete' && status === 'done' && server.uuid && (
          <Button size='xs' onClick={() => onAct('regenerate')}>
            Generate again
          </Button>
        )}
        {operation.is_restorable && (
          <Button size='xs' variant='default' onClick={() => onAct('restore')}>
            Restore
          </Button>
        )}
        {status === 'interrupted' && !isFinishing && (
          <Button size='xs' onClick={() => onAct('undo')}>
            Undo
          </Button>
        )}
        {status === 'interrupted' && (
          <Button size='xs' color={isFinishing ? undefined : 'gray'} onClick={() => onAct('keep')}>
            {isFinishing ? 'Unlock the server' : 'Keep as it is'}
          </Button>
        )}
        {operation.has_backup && (
          <Button size='xs' variant='subtle' color='red' onClick={() => onAct('delete-backup')}>
            Delete backup ({bytesToString(size * COPIES)})
          </Button>
        )}
      </Group>
    </div>
  );
}

/** Deletions and restores of every server, one server, or one chunk. */
export default function Operations({
  server,
  chunk,
  className,
}: {
  server?: string;
  chunk?: Place & ChunkPosition;
  className?: string;
}) {
  const queryClient = useQueryClient();
  const [open, setOpen] = useState<{ operation: Operation; action: Action } | null>(null);
  const { data } = usePollingResource({
    queryKey: [...chunksKey, 'operations', server ?? null],
    queryFn: () => getOperations(server),
    interval: 3000,
    retryOnError: 3,
  });
  const operations = (data ?? []).filter(
    (operation) =>
      !chunk ||
      (operation.world === chunk.world &&
        operation.dimension === chunk.dimension &&
        operation.chunks.some(({ x, z }) => x === chunk.x && z === chunk.z)),
  );

  // What a page shows about the chunks is outdated once a change to them ends.
  const running = operations.filter(({ status }) => status === 'running').length;
  const before = useRef(running);
  useEffect(() => {
    if (running < before.current) void queryClient.invalidateQueries({ queryKey: chunksKey });
    before.current = running;
  }, [running]);

  if (operations.length === 0) return null;

  const close = () => setOpen(null);

  return (
    <TitleCard title='Changes and backups' icon={faClockRotateLeft} className={className}>
      <Stack className='max-h-96 overflow-auto'>
        {operations.map((operation) => (
          <OperationRow
            key={operation.uuid}
            operation={operation}
            withServer={!server}
            onAct={(action) => setOpen({ operation, action })}
          />
        ))}
      </Stack>
      <Modal title={open && titleOf(open.action)} opened={open !== null} onClose={close} size='lg'>
        {open?.action === 'restore' && <RestoreContent operation={open.operation} onClose={close} />}
        {open?.action === 'regenerate' && <RegenerationView operation={open.operation} />}
        {open && open.action !== 'restore' && open.action !== 'regenerate' && (
          <DecisionContent operation={open.operation} action={open.action} onClose={close} />
        )}
      </Modal>
    </TitleCard>
  );
}
