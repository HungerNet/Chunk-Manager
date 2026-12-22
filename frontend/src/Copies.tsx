import { faFlask } from '@fortawesome/free-solid-svg-icons';
import { axiosInstance } from '@/api/axios.ts';
import TableLink from '@/elements/data-display/TableLink.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import { useResource } from '@/plugins/resource/useResource.ts';
import { type ChunkPosition, chunksKey, type Place } from './api.ts';
import { chunkLink } from './labels.tsx';

const EXPERIMENTS = 'dev.hungernet.serverexperiments';

/** The parts of an experiment that are used here. It belongs to another extension, so all of it can be missing. */
interface Experiment {
  uuid: string;
  name: string;
  server?: { uuid: string } | null;
  source?: { uuid: string | null; name: string };
}

async function getExperiments(): Promise<Experiment[]> {
  const { data } = await axiosInstance.get(`/api/admin/extensions/${EXPERIMENTS}/experiments`, {
    params: { filter: 'active', per_page: 100 },
  });

  return data?.experiments?.data ?? [];
}

/** Links to the same chunk on copies of the server, if the Server Experiments extension is installed. */
export default function Copies({ place, chunk }: { place: Place; chunk?: ChunkPosition }) {
  const isInstalled = window.extensionContext.extensions.some(({ packageName }) => packageName === EXPERIMENTS);
  const { data } = useResource({
    queryKey: [...chunksKey, 'copies'],
    queryFn: getExperiments,
    enabled: isInstalled,
    silent: true,
  });
  // Without an answer the other extension is off or too different.
  if (!isInstalled || !data) return null;

  const linkTo = (server: string) =>
    chunk ? chunkLink({ ...place, server }, chunk) : `/admin/servers/${server}/chunks`;
  const own = data.find(({ server }) => server?.uuid === place.server);
  if (own) {
    return (
      <Alert color='blue' icon={faFlask} title='This server is a copy'>
        Nothing you do here changes the original.
        {own.source?.uuid && (
          <>
            {' '}
            Once it works, do the same on <TableLink to={linkTo(own.source.uuid)}>{own.source.name}</TableLink>.
          </>
        )}
      </Alert>
    );
  }

  const copies = data.filter(({ server, source }) => server && source?.uuid === place.server);

  return (
    <Alert color='blue' icon={faFlask} title='Try it on a copy first'>
      Delete the chunk on a copy of this server and look at the result before you touch the original.{' '}
      {copies.map(({ uuid, name, server }) => (
        <span key={uuid}>
          Open <TableLink to={linkTo(server?.uuid ?? '')}>{name}</TableLink>.{' '}
        </span>
      ))}
      <TableLink to={`/admin/experiments/new?server=${place.server}`}>Create a copy</TableLink>.
    </Alert>
  );
}
