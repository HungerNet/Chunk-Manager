import { faBug, faCopy, faFileLines } from '@fortawesome/free-solid-svg-icons';
import { FontAwesomeIcon } from '@fortawesome/react-fontawesome';
import { useState } from 'react';
import { useNavigate, useParams } from 'react-router';
import Button from '@/elements/buttons/Button.tsx';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Badge from '@/elements/data-display/Badge.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import TitleCard from '@/elements/data-display/TitleCard.tsx';
import Group from '@/elements/layout/Group.tsx';
import Stack from '@/elements/layout/Stack.tsx';
import { Modal } from '@/elements/modals/Modal.tsx';
import ResourceView from '@/elements/ResourceView.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import Code from '@/elements/typography/Code.tsx';
import Text from '@/elements/typography/Text.tsx';
import { handleCopyToClipboard } from '@/lib/clipboard/copy.ts';
import { useResource } from '@/plugins/resource/useResource.ts';
import { useToast } from '@/providers/ToastProvider.tsx';
import {
  chunksKey,
  type Dimension,
  getProblem,
  getReport,
  getServerDetails,
  type ProblemDetails,
  updateProblems,
} from './api.ts';
import { chunkLink, dimensions, families, Row, useAction, VerdictBadge } from './labels.tsx';
import { placeOf } from './ProblemTable.tsx';

function ReportModal({ uuid, opened, onClose }: { uuid: string; opened: boolean; onClose: () => void }) {
  const { addToast } = useToast();
  const resource = useResource({
    queryKey: [...chunksKey, 'report', uuid],
    queryFn: () => getReport(uuid),
    enabled: opened,
    silent: true,
  });

  return (
    <Modal title='Issue report' opened={opened} onClose={onClose} size='xl'>
      <ResourceView resource={resource}>
        {(report) => (
          <Stack>
            <Text size='sm' c='dimmed'>
              IP addresses, paths, and the names of known players were removed. Read it once more before you share it.
            </Text>
            <Code block className='max-h-[50vh] overflow-auto'>
              {report}
            </Code>
            <Group>
              <Button leftSection={<FontAwesomeIcon icon={faCopy} />} onClick={handleCopyToClipboard(report, addToast)}>
                Copy
              </Button>
            </Group>
          </Stack>
        )}
      </ResourceView>
    </Modal>
  );
}

/** The error of a problem. Used on its own page and on the page of the chunk. */
export function ErrorCard({ problem }: { problem: ProblemDetails }) {
  const { run, running } = useAction();
  const [reporting, setReporting] = useState(false);
  const isOpen = problem.state === 'open';

  return (
    <TitleCard title={families[problem.signature.family]} icon={faBug}>
      <Stack>
        <Text fw={600} className='break-words'>
          {problem.signature.title}
        </Text>
        <div>
          <Row label='Seen'>
            {problem.count} {problem.count === 1 ? 'time' : 'times'}
          </Row>
          <Row label='First seen'>
            <FormattedTimestamp timestamp={problem.first_seen} />
          </Row>
          <Row label='Last seen'>
            <FormattedTimestamp timestamp={problem.last_seen} />
          </Row>
          {problem.is_approximate && <Row label='Accuracy'>Some times come from older logs and may be hours off</Row>}
          <Row label='Chunks with this error'>{problem.signature.chunks}</Row>
          {problem.signature.suspects.length > 0 && (
            <Row label='Appears in the trace'>
              <Group gap='xs' justify='flex-end'>
                {problem.signature.suspects.map((suspect) => (
                  <Badge key={suspect} color='violet' tt='none'>
                    {suspect}
                  </Badge>
                ))}
              </Group>
            </Row>
          )}
        </div>
        {problem.signature.chunks > 1 && (
          <Text size='sm' c='dimmed'>
            Example from the log, which can be about another chunk with this error:
          </Text>
        )}
        <Code block className='max-h-96 overflow-auto'>
          {problem.sample}
        </Code>
        <Group gap='xs'>
          <Button leftSection={<FontAwesomeIcon icon={faFileLines} />} onClick={() => setReporting(true)}>
            Issue report
          </Button>
          <Button
            color={isOpen ? 'green' : 'gray'}
            loading={running === 'state'}
            onClick={() => void run('state', () => updateProblems([problem.uuid], isOpen ? 'resolved' : 'open'))}
          >
            {isOpen ? 'Resolve' : 'Reopen'}
          </Button>
          {isOpen && (
            <Button
              color='gray'
              loading={running === 'ignore'}
              onClick={() => void run('ignore', () => updateProblems([problem.uuid], 'ignored'))}
            >
              Ignore
            </Button>
          )}
        </Group>
      </Stack>
      <ReportModal uuid={problem.uuid} opened={reporting} onClose={() => setReporting(false)} />
    </TitleCard>
  );
}

/** Some errors do not say which dimension they are about, so all of them can be looked at. */
function ChooseDimension({ problem }: { problem: ProblemDetails }) {
  const navigate = useNavigate();
  const server = useResource({
    queryKey: [...chunksKey, 'server', problem.server.uuid],
    queryFn: () => getServerDetails(problem.server.uuid),
    silent: true,
  });
  const world =
    server.data?.worlds.find(({ name }) => name === problem.world) ??
    server.data?.worlds.find(({ is_main }) => is_main);

  return (
    <TitleCard title='Unknown dimension'>
      <Stack>
        <Text>The log does not say which dimension this chunk is in. Look at each one to find out.</Text>
        {world && (
          <Group gap='xs'>
            {(Object.keys(dimensions) as Dimension[]).map((dimension) => (
              <Button
                key={dimension}
                variant='default'
                onClick={() =>
                  navigate(chunkLink({ server: problem.server.uuid, world: world.name, dimension }, problem))
                }
              >
                {dimensions[dimension]}
              </Button>
            ))}
          </Group>
        )}
      </Stack>
    </TitleCard>
  );
}

export default function ProblemView() {
  const { id = '' } = useParams();
  const resource = useResource({ queryKey: [...chunksKey, 'problem', id], queryFn: () => getProblem(id) });

  return (
    <ResourceView resource={resource}>
      {(problem) => {
        const place = placeOf(problem);

        return (
          <AdminContentContainer title={`Chunk ${problem.x}, ${problem.z}`} subtitle={problem.server.name}>
            <Stack>
              {place ? (
                <TitleCard title='Stored data'>
                  <Row label='Result'>
                    <VerdictBadge verdict={problem.verdict} />
                  </Row>
                  <Row label='Dimension'>{dimensions[place.dimension]}</Row>
                  <Row label='Details'>
                    <TableLink to={chunkLink(place, problem)}>Inspect this chunk</TableLink>
                  </Row>
                </TitleCard>
              ) : (
                <ChooseDimension problem={problem} />
              )}
              <ErrorCard problem={problem} />
            </Stack>
          </AdminContentContainer>
        );
      }}
    </ResourceView>
  );
}
