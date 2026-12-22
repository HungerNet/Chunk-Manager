import { faCircleInfo } from '@fortawesome/free-solid-svg-icons';
import { Route, Routes } from 'react-router';
import AdminContentContainer from '@/elements/containers/AdminContentContainer.tsx';
import Alert from '@/elements/feedback/Alert.tsx';
import { useResource } from '@/plugins/resource/useResource.ts';
import { chunksKey, getServerOverviews } from './api.ts';
import ChunkView from './ChunkView.tsx';
import Operations from './Operations.tsx';
import ProblemTable, { useProblems } from './ProblemTable.tsx';
import ProblemView from './ProblemView.tsx';

function Problems() {
  const problems = useProblems({});
  const servers = useResource({ queryKey: [...chunksKey, 'servers'], queryFn: getServerOverviews });
  const failing = servers.data?.filter((server) => server.is_monitored && server.last_error) ?? [];

  return (
    <AdminContentContainer
      title='Chunks'
      subtitle='Errors about chunks from the logs of every monitored server.'
      search={problems.search}
      setSearch={problems.setSearch}
    >
      {servers.data?.every((server) => !server.is_monitored) && (
        <Alert mb='md' color='blue' icon={faCircleInfo} title='No server is monitored'>
          Open a server under Servers and turn on monitoring in its Chunks tab.
        </Alert>
      )}
      {failing.length > 0 && (
        <Alert mb='md' color='yellow' icon={faCircleInfo} title='Some logs could not be read'>
          {failing.map((server) => server.name).join(', ')}
        </Alert>
      )}
      <Operations className='mb-4' />
      <ProblemTable problems={problems} withServer />
    </AdminContentContainer>
  );
}

export default function Chunks() {
  return (
    <Routes>
      <Route path='/' element={<Problems />} />
      <Route path='/problems/:id' element={<ProblemView />} />
      <Route path='/servers/:server' element={<ChunkView />} />
    </Routes>
  );
}
