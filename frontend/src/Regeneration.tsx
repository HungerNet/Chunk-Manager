import { faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import CopyOnClick from '@/elements/CopyOnClick.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Code from '@/elements/typography/Code.tsx';
import Text from '@/elements/typography/Text.tsx';
import { usePollingResource } from '@/plugins/resource/usePollingResource.ts';
import { type ChunkProgress, chunksKey, getRegeneration, type Operation, type Regeneration } from './api.ts';
import { chunkLink } from './labels.tsx';

const progresses: Record<ChunkProgress['progress'], { label: string; color: string }> = {
  missing: { label: 'Not saved yet', color: 'gray' },
  unfinished: { label: 'Not finished', color: 'blue' },
  generated: { label: 'Generated', color: 'green' },
  restored: { label: 'Restored', color: 'violet' },
  damaged: { label: 'Damaged', color: 'red' },
  unsupported: { label: 'Not supported', color: 'gray' },
};

function ChunkRow({ operation, item }: { operation: Operation; item: ChunkProgress }) {
  const { chunk, progress, saved, teleport, errors } = item;
  const { label, color } = progresses[progress];
  const isWaiting = progress === 'missing' || progress === 'unfinished';
  const place = { server: operation.server.uuid ?? '', world: operation.world, dimension: operation.dimension };

  return (
    <div className='min-w-0'>
      <div className='flex flex-wrap items-center gap-2'>
        <TableLink to={chunkLink(place, chunk)}>
          {chunk.x}, {chunk.z}
        </TableLink>
        <Badge color={color}>{label}</Badge>
        <Text size='sm' c='dimmed' component='div'>
          {isWaiting ? (
            `Center at ${chunk.x * 16 + 8}, ${chunk.z * 16 + 8}`
          ) : (
            <>Saved {saved ? <FormattedTimestamp timestamp={saved} /> : 'at an unknown time'}</>
          )}
        </Text>
      </div>
      {isWaiting && teleport && (
        <CopyOnClick content={teleport}>
          <Code className='break-all'>{teleport}</Code>
        </CopyOnClick>
      )}
      {errors.map(({ uuid, title, is_known }) => (
        <Text key={uuid} size='sm' c='yellow'>
          {is_known ? 'The same error came back: ' : 'New error: '}
          <TableLink to={`/admin/chunks/problems/${uuid}`}>{title}</TableLink>
        </Text>
      ))}
    </div>
  );
}

function RegenerationContent({ operation, regeneration }: { operation: Operation; regeneration: Regeneration }) {
  const { state, is_monitored, uuid_short, chunks } = regeneration;
  const isWaiting = chunks.some(({ progress }) => progress === 'missing' || progress === 'unfinished');

  return (
    <Stack>
      {isWaiting && (
        <>
          <Alert color='yellow' icon={faTriangleExclamation} title='The result can look different'>
            It depends on the seed, the Minecraft version, the mods, the data packs, and the generator settings. If any
            of them changed since the area was made, edges to the chunks around it can be visible. If a mod caused the
            error, it will probably come back, and it can crash the server. Restore the chunk if that happens.
          </Alert>
          <ol className='list-decimal pl-5 space-y-1'>
            <li>
              {state === 'offline' ? (
                <>
                  Start the server in its <TableLink to={`/server/${uuid_short}`}>console</TableLink>.
                </>
              ) : (
                'The server is on.'
              )}
            </li>
            <li>
              Go to the chunk as an operator, in creative or spectator mode. If spectators do not generate chunks on
              this server, use creative. One visit covers every chunk within the view distance.
              {chunks.some(({ teleport }) => teleport) && ' The commands below work from Minecraft 1.13 on.'}
            </li>
            <li>
              Wait until the server saves the world. That can take a few minutes. This list updates by itself and only
              reads.
            </li>
          </ol>
        </>
      )}
      {!is_monitored && (
        <Text size='sm' c='yellow'>
          The logs of this server are not watched, so errors do not show up here.
        </Text>
      )}
      <Stack gap='sm' className='max-h-96 overflow-auto'>
        {chunks.map((item) => (
          <ChunkRow key={`${item.chunk.x},${item.chunk.z}`} operation={operation} item={item} />
        ))}
      </Stack>
    </Stack>
  );
}

/** Guides through generating deleted chunks again. The extension itself sends nothing to the server. */
export default function RegenerationView({ operation }: { operation: Operation }) {
  const resource = usePollingResource({
    queryKey: [...chunksKey, 'regeneration', operation.uuid],
    queryFn: () => getRegeneration(operation.uuid),
    interval: 10_000,
    retryOnError: 3,
  });

  return (
    <ResourceView resource={resource}>
      {(regeneration) => <RegenerationContent operation={operation} regeneration={regeneration} />}
    </ResourceView>
  );
}
