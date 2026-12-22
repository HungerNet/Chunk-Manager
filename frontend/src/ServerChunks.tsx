import {
  faArrowRight,
  faClockRotateLeft,
  faFileLines,
  faLocationCrosshairs,
  faMagnifyingGlass,
  faTriangleExclamation,
} from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import { useNavigate } from 'react-router';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import Progress from '@/elements/feedback/Progress.tsx';
import Select from '@/elements/input/Select.tsx';
import Switch from '@/elements/input/Switch.tsx';
import TagsInput from '@/elements/input/TagsInput.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import Group from '@/elements/layout/Group.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Text from '@/elements/typography/Text.tsx';
import { usePollingResource } from '@/plugins/resource/usePollingResource.ts';
import {
  cancelScan,
  chunksKey,
  type Dimension,
  getServerDetails,
  importLogs,
  type Place,
  type Scan,
  type ServerDetails,
  startScan,
  updateServer,
} from './api.ts';
import { chunkLink, dimensions, parseCoordinates, Row, useAction } from './labels.tsx';
import Operations from './Operations.tsx';
import ProblemTable, { useProblems } from './ProblemTable.tsx';

function Monitoring({ server }: { server: ServerDetails }) {
  const { run, running } = useAction();
  const [worlds, setWorlds] = useState(server.extra_worlds);
  const isChanged = worlds.join('\n') !== server.extra_worlds.join('\n');

  return (
    <TitleCard title='Logs' icon={faFileLines}>
      <Stack>
        <Switch
          label='Watch the logs of this server'
          description='Finds errors about chunks. Nothing on the server is changed.'
          checked={server.is_monitored}
          disabled={running !== null}
          onChange={(event) =>
            void run('monitoring', () => updateServer(server.uuid, event.target.checked, server.extra_worlds))
          }
        />
        <div>
          {server.minecraft && <Row label='Minecraft'>{server.minecraft}</Row>}
          {server.software && <Row label='Software'>{server.software}</Row>}
          {server.last_check && (
            <Row label='Last check'>
              <FormattedTimestamp timestamp={server.last_check} />
            </Row>
          )}
        </div>
        {server.last_error && <Text c='red'>{server.last_error}</Text>}
        {server.is_behind && <Text c='yellow'>The log grows faster than it is read, so new errors show up late.</Text>}
        <Group gap='xs'>
          <Button
            variant='default'
            leftSection={<FontAwesomeIcon icon={faClockRotateLeft} />}
            loading={running === 'import' || server.import !== null}
            onClick={() => void run('import', () => importLogs(server.uuid), 'Reading older logs.')}
          >
            Read older logs
          </Button>
          {server.import && server.import.remaining > 0 && (
            <Text size='sm' c='dimmed'>
              {server.import.remaining} files left
            </Text>
          )}
        </Group>
        <TagsInput
          label='More worlds'
          description='Folders of worlds other than the main one, such as those of a multiworld plugin.'
          value={worlds}
          onChange={setWorlds}
        />
        {isChanged && (
          <Group>
            <Button
              loading={running === 'worlds'}
              onClick={() => void run('worlds', () => updateServer(server.uuid, server.is_monitored, worlds), 'Saved.')}
            >
              Save worlds
            </Button>
          </Group>
        )}
      </Stack>
    </TitleCard>
  );
}

function PlaceSelects({
  server,
  place,
  onChange,
}: {
  server: ServerDetails;
  place: Place;
  onChange: (place: Place) => void;
}) {
  return (
    <div className='flex flex-wrap gap-2'>
      {server.worlds.length > 1 && (
        <Select
          label='World'
          className='grow'
          allowDeselect={false}
          data={server.worlds.map(({ name }) => name)}
          value={place.world}
          onChange={(world) => world && onChange({ ...place, world })}
        />
      )}
      <Select
        label='Dimension'
        className='grow'
        allowDeselect={false}
        data={Object.entries(dimensions).map(([value, label]) => ({ value, label }))}
        value={place.dimension}
        onChange={(dimension) => dimension && onChange({ ...place, dimension: dimension as Dimension })}
      />
    </div>
  );
}

function FindChunk({
  server,
  place,
  onChange,
}: {
  server: ServerDetails;
  place: Place;
  onChange: (place: Place) => void;
}) {
  const navigate = useNavigate();
  const [text, setText] = useState('');
  const [unit, setUnit] = useState('chunk');
  const entered = parseCoordinates(text);
  const chunk = entered && (unit === 'chunk' ? entered : { x: entered.x >> 4, z: entered.z >> 4 });

  return (
    <TitleCard title='Inspect a chunk' icon={faLocationCrosshairs}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (chunk) navigate(chunkLink(place, chunk));
        }}
      >
        <Stack>
          <PlaceSelects server={server} place={place} onChange={onChange} />
          <SegmentedControl
            value={unit}
            onChange={setUnit}
            data={[
              { value: 'chunk', label: 'Chunk' },
              { value: 'block', label: 'Block' },
            ]}
          />
          <TextInput
            label='X and Z'
            placeholder={unit === 'chunk' ? '-98, 412' : '-1560, 6600'}
            value={text}
            onChange={(event) => setText(event.target.value)}
          />
          {chunk && (
            <Text size='sm' c='dimmed'>
              Chunk {chunk.x}, {chunk.z} in r.{chunk.x >> 5}.{chunk.z >> 5}.mca
            </Text>
          )}
          <Group>
            <Button type='submit' disabled={!chunk} leftSection={<FontAwesomeIcon icon={faArrowRight} />}>
              Inspect
            </Button>
          </Group>
        </Stack>
      </form>
    </TitleCard>
  );
}

const scanStates: Record<Scan['status'], { label: string; color: string }> = {
  running: { label: 'Running', color: 'blue' },
  done: { label: 'Done', color: 'green' },
  cancelled: { label: 'Cancelled', color: 'gray' },
  failed: { label: 'Failed', color: 'red' },
};

function ScanResult({ scan, server }: { scan: Scan; server: string }) {
  const { run, running } = useAction();
  const place = { server, world: scan.world, dimension: scan.dimension };
  const { label, color } = scanStates[scan.status];

  return (
    <div className='min-w-0'>
      <div className='flex flex-wrap items-center gap-2'>
        <Text fw={600}>
          {scan.world}, {dimensions[scan.dimension]}
        </Text>
        <Badge color={color}>{scan.cancel_requested && scan.status === 'running' ? 'Cancelling' : label}</Badge>
        <Text size='sm' c='dimmed' component='div'>
          {scan.is_thorough ? 'Thorough' : 'Quick'}, by {scan.created_by},{' '}
          <FormattedTimestamp timestamp={scan.created} />
        </Text>
      </div>
      {scan.status === 'running' && (
        <Group my='xs' wrap='nowrap'>
          <Progress
            className='grow'
            indeterminate={scan.files_total === 0}
            value={(scan.files_done / Math.max(scan.files_total, 1)) * 100}
          />
          <Button
            size='xs'
            color='gray'
            disabled={scan.cancel_requested}
            loading={running === 'cancel'}
            onClick={() => void run('cancel', () => cancelScan(scan.uuid))}
          >
            Cancel
          </Button>
        </Group>
      )}
      {scan.error && <Text c='red'>{scan.error}</Text>}
      <Text size='sm'>
        {scan.files_done} of {scan.files_total} files, {scan.chunks.toLocaleString()} chunks,{' '}
        {scan.faults === 0 ? 'no damage found' : `${scan.faults} damaged`}
      </Text>
      {scan.findings.length > 0 && (
        <ul className='max-h-64 overflow-auto text-sm list-disc pl-5'>
          {scan.findings.map(({ file, chunk, message, is_provisional }) => (
            <li key={`${file} ${chunk?.x},${chunk?.z}`} className='break-words'>
              {chunk ? (
                <TableLink to={chunkLink(place, chunk)}>
                  {chunk.x}, {chunk.z}
                </TableLink>
              ) : (
                file
              )}{' '}
              {message}
              {is_provisional && ' This may only be a save in progress.'}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Scans({ server, place, onChange }: { server: ServerDetails; place: Place; onChange: (place: Place) => void }) {
  const { run, running } = useAction();
  const [depth, setDepth] = useState('quick');
  const isRunning = server.scans.some((scan) => scan.status === 'running');

  return (
    <TitleCard title='Scan for damage' icon={faMagnifyingGlass}>
      <Stack>
        <PlaceSelects server={server} place={place} onChange={onChange} />
        <SegmentedControl
          value={depth}
          onChange={setDepth}
          data={[
            { value: 'quick', label: 'Quick' },
            { value: 'thorough', label: 'Thorough' },
          ]}
        />
        <Text size='sm' c='dimmed'>
          {depth === 'quick'
            ? 'Checks the index of every region file. It misses chunks whose content is damaged.'
            : 'Reads and unpacks every chunk. This takes a while and reads the whole dimension from the disk.'}
        </Text>
        <Group>
          <Button
            disabled={isRunning}
            loading={running === 'scan'}
            onClick={() => void run('scan', () => startScan(place, depth === 'thorough'))}
          >
            Start scan
          </Button>
        </Group>
        {server.scans.map((scan) => (
          <ScanResult key={scan.uuid} scan={scan} server={server.uuid} />
        ))}
      </Stack>
    </TitleCard>
  );
}

function ServerContent({ server }: { server: ServerDetails }) {
  const main = server.worlds.find((world) => world.is_main)?.name ?? '';
  const [chosen, setChosen] = useState<Place | null>(null);
  const place = chosen ?? { server: server.uuid, world: main, dimension: 'overworld' };
  const problems = useProblems({ server: server.uuid });

  return (
    <AdminContentContainer
      title='Chunks'
      subtitle='Errors about chunks of this server, and what is stored for them.'
      fullscreen
      titleOrder={2}
      search={problems.search}
      setSearch={problems.setSearch}
    >
      <Stack>
        {server.problem && (
          <Alert color='yellow' icon={faTriangleExclamation} title='The files of this server cannot be read'>
            {server.problem}
          </Alert>
        )}
        <div className='grid grid-cols-1 xl:grid-cols-3 gap-4 items-start'>
          <Monitoring server={server} />
          <FindChunk server={server} place={place} onChange={setChosen} />
          <Scans server={server} place={place} onChange={setChosen} />
        </div>
        <Operations server={server.uuid} />
        <div>
          <ProblemTable problems={problems} withServer={false} />
        </div>
      </Stack>
    </AdminContentContainer>
  );
}

export default function ServerChunks({ serverUuid }: { serverUuid: string }) {
  const resource = usePollingResource({
    queryKey: [...chunksKey, 'server', serverUuid],
    queryFn: () => getServerDetails(serverUuid),
    interval: 3000,
    retryOnError: 3,
  });

  return <ResourceView resource={resource}>{(server) => <ServerContent server={server} />}</ResourceView>;
}
