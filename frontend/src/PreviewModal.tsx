import { faCircleInfo, faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import { Modal } from '@/elements/modals/Modal.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString } from '@/lib/format/size.ts';
import { useResource } from '@/plugins/resource/useResource.ts';
import { type ChunkPosition, chunksKey, getPreview, type Place, type Preview } from './api.ts';
import { VerdictBadge } from './labels.tsx';

function PreviewContent({ preview }: { preview: Preview }) {
  return (
    <Stack>
      <Alert color='blue' icon={faCircleInfo} title='Nothing is deleted'>
        This only shows what a deletion would touch. Chunk Manager cannot delete chunks yet.
      </Alert>
      {preview.state !== 'offline' && (
        <Alert color='yellow' icon={faTriangleExclamation} title='The server is not offline'>
          It can change these files at any time, so the preview may be outdated already.
        </Alert>
      )}

      <TitleCard title='Chunks'>
        <Stack gap='sm'>
          {preview.chunks.map(({ chunk, verdict, summary, warnings }) => (
            <div key={`${chunk.x},${chunk.z}`}>
              <div className='flex flex-wrap items-center gap-2'>
                <Text fw={600}>
                  {chunk.x}, {chunk.z}
                </Text>
                <VerdictBadge verdict={verdict} />
              </div>
              <Text size='sm'>{summary}</Text>
              {warnings.map((warning) => (
                <Text key={warning} size='sm' c='yellow'>
                  {warning}
                </Text>
              ))}
            </div>
          ))}
        </Stack>
      </TitleCard>

      <TitleCard title='Files'>
        <Stack gap='sm'>
          {preview.files.length === 0 && <Text>None of these chunks have anything stored.</Text>}
          {preview.files.map(({ file, sha256, entries }) => (
            <div key={file} className='min-w-0'>
              <Text fw={600} className='break-all'>
                {file}
              </Text>
              {sha256 && (
                <Text size='xs' c='dimmed' className='break-all'>
                  SHA-256 {sha256}
                </Text>
              )}
              {entries.map(({ chunk, slot, bytes, external_file, is_damaged }) => (
                <Text key={slot} size='sm' className='break-words'>
                  Chunk {chunk.x}, {chunk.z} in slot {slot}
                  {bytes !== null && `, ${bytesToString(bytes)}`}
                  {is_damaged && ', damaged'}
                  {external_file && `, with its own file ${external_file}`}
                </Text>
              ))}
            </div>
          ))}
        </Stack>
      </TitleCard>
    </Stack>
  );
}

export default function PreviewModal({
  opened,
  onClose,
  place,
  chunks,
}: {
  opened: boolean;
  onClose: () => void;
  place: Place;
  chunks: ChunkPosition[];
}) {
  const positions = chunks.map(({ x, z }) => ({ x, z }));
  const resource = useResource({
    queryKey: [...chunksKey, 'preview', place, positions],
    queryFn: () => getPreview(place, positions),
    enabled: opened,
    silent: true,
  });

  return (
    <Modal title='Preview deletion' opened={opened} onClose={onClose} size='xl'>
      <ResourceView resource={resource}>{(preview) => <PreviewContent preview={preview} />}</ResourceView>
    </Modal>
  );
}
