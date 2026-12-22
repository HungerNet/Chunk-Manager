import { faRotate, faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import { useParams, useSearchParams } from 'react-router';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString } from '@/lib/format/size.ts';
import { useResource } from '@/plugins/resource/useResource.ts';
import { type ChunkDetails, chunksKey, type Dimension, getChunk, type StoredChunk, type Tally } from './api.ts';
import Copies from './Copies.tsx';
import DeleteModal from './DeleteModal.tsx';
import { dimensions, Row, storages, VerdictBadge } from './labels.tsx';
import Operations from './Operations.tsx';
import { ErrorCard } from './ProblemView.tsx';

const states: Record<StoredChunk['content']['state'], { label: string; color: string }> = {
  absent: { label: 'Nothing stored', color: 'gray' },
  healthy: { label: 'Readable', color: 'green' },
  faulty: { label: 'Damaged', color: 'red' },
  unsupported: { label: 'Not supported', color: 'gray' },
};

function TallyRow({ label, tally }: { label: string; tally: Tally | null }) {
  if (!tally) return null;

  const [most, ...others] = Object.entries(tally.ids)
    .sort(([, a], [, b]) => b - a)
    .map(([id, count]) => `${count} × ${id}`);
  const shown = [most, ...others.slice(0, 7)].filter(Boolean).join(', ');

  return (
    <Row label={label}>
      {tally.total}
      {shown && (
        <Text size='xs' c='dimmed' className='break-words'>
          {shown}
          {others.length > 7 && ` and ${others.length - 7} more kinds`}
        </Text>
      )}
    </Row>
  );
}

function StoredCard({ part }: { part: StoredChunk }) {
  const { content } = part;
  const { label, color } = states[content.state];
  const data = content.state === 'healthy' || content.state === 'faulty' ? content.data : null;

  return (
    <TitleCard title={storages[part.storage]} rightSection={<Badge color={color}>{label}</Badge>}>
      {content.state === 'faulty' && (
        <Text mb='sm' c='red'>
          {content.message}
        </Text>
      )}
      {content.state === 'unsupported' && <Text mb='sm'>This cannot be judged, because {content.reason}.</Text>}
      <Row label='File'>
        <span className='break-all'>{part.file}</span>
        {!part.file_exists && ' (does not exist)'}
      </Row>
      {part.external_file && (
        <Row label='Own file'>
          <span className='break-all'>{part.external_file}</span>
        </Row>
      )}
      {part.saved && (
        <Row label='Saved'>
          <FormattedTimestamp timestamp={part.saved} />
        </Row>
      )}
      {part.stored_bytes !== null && (
        <Row label='Size'>
          {bytesToString(part.stored_bytes)}, {part.compression}
        </Row>
      )}
      {part.entry && (
        <Row label='Position'>
          {part.entry.sectors} {part.entry.sectors === 1 ? 'sector' : 'sectors'} from sector {part.entry.sector}
        </Row>
      )}
      {data?.data_version != null && <Row label='Data version'>{data.data_version}</Row>}
      {data?.status && (
        <Row label='Generation'>
          {data.status}
          {data.is_complete === false && ' (not finished)'}
        </Row>
      )}
      {data?.sections != null && <Row label='Sections'>{data.sections}</Row>}
      <TallyRow label='Block entities' tally={data?.block_entities ?? null} />
      <TallyRow label='Entities' tally={data?.entities ?? null} />
    </TitleCard>
  );
}

function ChunkContent({ chunk }: { chunk: ChunkDetails }) {
  return (
    <Stack>
      {chunk.state !== 'offline' && (
        <Alert color='yellow' icon={faTriangleExclamation} title='The server is not offline'>
          The newest changes may only be in its memory. This page shows what is saved on the disk.
        </Alert>
      )}
      {chunk.folders.length === 0 && (
        <Alert color='gray' icon={faTriangleExclamation} title='No region files'>
          This dimension has no region files, so nothing is stored for this chunk.
        </Alert>
      )}
      {chunk.folders.length > 1 && (
        <Alert color='yellow' icon={faTriangleExclamation} title='Several folders'>
          This dimension has more than one folder, usually because the server software was changed. The one that changed
          last is most likely in use.
        </Alert>
      )}

      {chunk.folders.map(({ folder, parts, assessment }) => (
        <Stack key={folder.path}>
          <TitleCard
            title={chunk.folders.length > 1 ? `Result for ${folder.path}` : 'Result'}
            rightSection={
              <>
                <VerdictBadge verdict={assessment.verdict} />
                {chunk.folders.length > 1 && !folder.is_active && <Badge color='gray'>Probably unused</Badge>}
              </>
            }
          >
            <Stack gap='sm'>
              <Text>{assessment.summary}</Text>
              <ul className='list-disc pl-5'>
                {assessment.evidence.map((line) => (
                  <li key={line}>{line}</li>
                ))}
              </ul>
              {assessment.warnings.map((warning) => (
                <Text key={warning} c='yellow'>
                  {warning}
                </Text>
              ))}
            </Stack>
          </TitleCard>
          <div className='grid grid-cols-1 xl:grid-cols-3 gap-4'>
            {parts.map((part) => (
              <StoredCard key={part.storage} part={part} />
            ))}
          </div>
        </Stack>
      ))}

      {chunk.problems.map((problem) => (
        <ErrorCard key={problem.uuid} problem={problem} />
      ))}
    </Stack>
  );
}

export default function ChunkView() {
  const { server = '' } = useParams();
  const [query] = useSearchParams();
  const [deleting, setDeleting] = useState(false);
  const place = {
    server,
    world: query.get('world') ?? '',
    dimension: (query.get('dimension') ?? 'overworld') as Dimension,
  };
  const position = { x: Number(query.get('x')), z: Number(query.get('z')) };
  const resource = useResource({
    queryKey: [...chunksKey, 'chunk', place, position],
    queryFn: () => getChunk(place, position),
  });

  return (
    <AdminContentContainer
      title={`Chunk ${position.x}, ${position.z}`}
      subtitle={
        resource.data
          ? `${resource.data.server.name}, ${place.world}, ${dimensions[place.dimension]}, blocks ${position.x * 16}, ${position.z * 16} to ${position.x * 16 + 15}, ${position.z * 16 + 15}`
          : undefined
      }
      contentRight={
        <Group gap='xs'>
          <Button
            variant='default'
            loading={resource.loading}
            leftSection={<FontAwesomeIcon icon={faRotate} />}
            onClick={() => void resource.refetch()}
          >
            Inspect again
          </Button>
          <Button color='red' onClick={() => setDeleting(true)}>
            Delete
          </Button>
        </Group>
      }
    >
      <Stack>
        <Copies place={place} chunk={position} />
        <Operations server={server} chunk={{ ...place, ...position }} />
        <ResourceView resource={resource}>{(chunk) => <ChunkContent chunk={chunk} />}</ResourceView>
      </Stack>
      <DeleteModal opened={deleting} onClose={() => setDeleting(false)} place={place} chunks={[position]} />
    </AdminContentContainer>
  );
}
