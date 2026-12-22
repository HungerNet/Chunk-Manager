import { faTriangleExclamation } from '@fortawesome/free-solid-svg-icons';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import { Modal } from '@/elements/modals/Modal.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import Text from '@/elements/typography/Text.tsx';
import { bytesToString } from '@/lib/format/size.ts';
import { useResource } from '@/plugins/resource/useResource.ts';
import { type ChunkPosition, chunksKey, deleteChunks, getPreview, type Place, type Preview } from './api.ts';
import ConfirmForm from './ConfirmForm.tsx';
import Copies from './Copies.tsx';
import { Blockers, useAction, VerdictBadge } from './labels.tsx';

function PreviewContent({ preview }: { preview: Preview }) {
  return (
    <Stack>
      <Alert color='red' icon={faTriangleExclamation} title='Everything in these chunks is removed'>
        That includes buildings, chests, and entities. Minecraft generates each chunk again when someone gets close to
        it. A backup of every file is made first, so the chunks can be restored later.
      </Alert>
      <Blockers blockers={preview.blockers} />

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
          {preview.files.map(({ file, sha256, is_moved, entries }) => (
            <div key={file} className='min-w-0'>
              <Text fw={600} className='break-all'>
                {file}
              </Text>
              {sha256 && (
                <Text size='xs' c='dimmed' className='break-all'>
                  SHA-256 {sha256}
                </Text>
              )}
              {is_moved && <Text size='sm'>The whole file belongs to a chunk above and moves into the backup.</Text>}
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

export default function DeleteModal({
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
  const { run, running } = useAction();
  const positions = chunks.map(({ x, z }) => ({ x, z }));
  const resource = useResource({
    queryKey: [...chunksKey, 'preview', place, positions],
    queryFn: () => getPreview(place, positions),
    enabled: opened,
    silent: true,
  });

  return (
    <Modal title='Delete chunks' opened={opened} onClose={onClose} size='xl'>
      <ResourceView resource={resource}>
        {(preview) => (
          <Stack>
            <Copies place={place} chunk={positions.length === 1 ? positions[0] : undefined} />
            <PreviewContent preview={preview} />
            <ConfirmForm
              phrase={preview.confirmation}
              label='Delete'
              disabled={preview.blockers.length > 0}
              loading={running !== null}
              onConfirm={(confirmation) =>
                void run(
                  'delete',
                  () => deleteChunks(place, positions, preview, confirmation),
                  'Deletion started.',
                ).then((isStarted) => isStarted && onClose())
              }
            >
              <Text size='sm' c='dimmed'>
                The server cannot be started until this is finished. It is not started afterwards.
              </Text>
            </ConfirmForm>
          </Stack>
        )}
      </ResourceView>
    </Modal>
  );
}
