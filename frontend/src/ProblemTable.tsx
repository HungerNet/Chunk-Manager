import { useEffect, useState } from 'react';
import ActionBar from '@/elements/ActionBar.tsx';
import Button from '@/elements/buttons/Button.tsx';
import Table, {
  TableData,
  TableRow,
  TableSelectionCell,
  tableSelectionHeader,
} from '@/elements/data-display/Table.tsx';
import TableLink from '@/elements/data-display/TableLink.tsx';
import Select from '@/elements/input/Select.tsx';
import TextInput from '@/elements/input/TextInput.tsx';
import SegmentedControl from '@/elements/layout/SegmentedControl.tsx';
import FormattedTimestamp from '@/elements/time/FormattedTimestamp.tsx';
import { useResource } from '@/plugins/resource/useResource.ts';
import { useSearchablePaginatedTable } from '@/plugins/resource/useSearchablePaginatedTable.ts';
import {
  chunksKey,
  getProblems,
  getServerOverviews,
  type Place,
  type Problem,
  type ProblemFilter,
  type ProblemState,
  updateProblems,
} from './api.ts';
import {
  chunkLink,
  dimensions,
  families,
  parseCoordinates,
  toOptions,
  useAction,
  VerdictBadge,
  verdicts,
} from './labels.tsx';
import PreviewModal from './PreviewModal.tsx';

/** Where a problem is, unless its log line did not say. */
export function placeOf(problem: Problem): Place | null {
  return problem.world && problem.dimension
    ? { server: problem.server.uuid, world: problem.world, dimension: problem.dimension }
    : null;
}

/** The place that all problems share. */
function commonPlace(problems: Problem[]): Place | null {
  const places = problems.map(placeOf);
  const [first] = places;

  return first &&
    places.every(
      (place) => place?.server === first.server && place.world === first.world && place.dimension === first.dimension,
    )
    ? first
    : null;
}

export function useProblems(fixed: ProblemFilter) {
  const [filter, setFilter] = useState<ProblemFilter>({ state: 'open', ...fixed });
  const [position, setPosition] = useState('');

  const isRegion = /^\s*r\.-?\d+\.-?\d+\.mca\s*$/.test(position);
  // An unfinished input would only give an error.
  const isChunk = !isRegion && parseCoordinates(position) !== null;
  const active: ProblemFilter = {
    ...filter,
    chunk: isChunk ? position : undefined,
    region: isRegion ? position : undefined,
  };
  const table = useSearchablePaginatedTable({
    queryKey: [...chunksKey, 'problems'],
    fetcher: (page, search, perPage) => getProblems(page, perPage, search, active),
    deps: [active],
    refetchInterval: 15_000,
  });

  return { ...table, filter, setFilter, position, setPosition };
}

export default function ProblemTable({
  problems,
  withServer,
}: {
  problems: ReturnType<typeof useProblems>;
  withServer: boolean;
}) {
  const { data, loading, error, setPage, setPerPage, filter, setFilter, position, setPosition } = problems;
  const { run, running } = useAction();
  const servers = useResource({ queryKey: [...chunksKey, 'servers'], queryFn: getServerOverviews });
  const [selected, setSelected] = useState<Map<string, Problem>>(new Map());
  const [previewing, setPreviewing] = useState(false);

  useEffect(() => setSelected(new Map()), [filter, position]);

  const rows = data?.data ?? [];
  const chosen = [...selected.values()];
  const place = commonPlace(chosen);
  const worlds = servers.data?.find((server) => server.uuid === filter.server)?.worlds ?? [];

  const select = (problems: Problem[], isSelected: boolean) =>
    setSelected((current) => {
      const next = new Map(current);
      for (const problem of problems) {
        if (isSelected) next.set(problem.uuid, problem);
        else next.delete(problem.uuid);
      }
      return next;
    });
  const change = (state: ProblemState, message: string) =>
    run(state, () => updateProblems([...selected.keys()], state), message).then((isDone) => {
      if (isDone) setSelected(new Map());
    });
  const filterSelect = (key: keyof ProblemFilter, label: string, options: { value: string; label: string }[]) => (
    <Select
      aria-label={label}
      placeholder={label}
      className='w-48'
      clearable
      data={options}
      value={filter[key] ?? null}
      onChange={(value) =>
        setFilter((current) => ({
          ...current,
          [key]: value ?? undefined,
          ...(key === 'server' ? { world: undefined } : {}),
        }))
      }
    />
  );

  return (
    <>
      <div className='flex flex-wrap gap-2 mb-4 items-center'>
        <SegmentedControl
          value={filter.state}
          onChange={(value) => setFilter((current) => ({ ...current, state: value as ProblemState }))}
          data={[
            { value: 'open', label: 'Open' },
            { value: 'ignored', label: 'Ignored' },
            { value: 'resolved', label: 'Resolved' },
          ]}
        />
        {withServer &&
          filterSelect(
            'server',
            'Any server',
            (servers.data ?? []).map((server) => ({ value: server.uuid, label: server.name })),
          )}
        {worlds.length > 1 &&
          filterSelect(
            'world',
            'Any world',
            worlds.map((world) => ({ value: world, label: world })),
          )}
        {filterSelect('dimension', 'Any dimension', [
          ...toOptions(dimensions),
          { value: 'unknown', label: 'Unknown dimension' },
        ])}
        {filterSelect('family', 'Any error', toOptions(families))}
        {filterSelect('verdict', 'Any result', [
          ...Object.entries(verdicts).map(([value, { label }]) => ({ value, label })),
          { value: 'none', label: 'Not inspected' },
        ])}
        <TextInput
          aria-label='Chunk or region file'
          placeholder='-98, 412 or r.-4.12.mca'
          className='w-56'
          value={position}
          onChange={(event) => setPosition(event.target.value)}
        />
      </div>

      <Table
        columns={[
          tableSelectionHeader({
            checked: rows.length > 0 && rows.every((row) => selected.has(row.uuid)),
            indeterminate: rows.some((row) => selected.has(row.uuid)) && !rows.every((row) => selected.has(row.uuid)),
            onChange: (isSelected) => select(rows, isSelected),
          }),
          { name: 'Chunk' },
          ...(withServer ? [{ name: 'Server' }] : []),
          { name: 'Dimension' },
          { name: 'Error' },
          { name: 'Stored data' },
          { name: 'Count' },
          { name: 'Last seen' },
        ]}
        loading={loading}
        error={error}
        pagination={data}
        onPageSelect={setPage}
        onPerPageSelect={setPerPage}
      >
        {rows.map((problem) => {
          const place = placeOf(problem);

          return (
            <TableRow key={problem.uuid}>
              <TableSelectionCell
                id={problem.uuid}
                checked={selected.has(problem.uuid)}
                onChange={(isSelected) => select([problem], isSelected)}
              />
              <TableData>
                <TableLink to={place ? chunkLink(place, problem) : `/admin/chunks/problems/${problem.uuid}`}>
                  {problem.x}, {problem.z}
                </TableLink>
              </TableData>
              {withServer && (
                <TableData>
                  <TableLink to={`/admin/servers/${problem.server.uuid}/chunks`}>{problem.server.name}</TableLink>
                </TableData>
              )}
              <TableData>{problem.dimension ? dimensions[problem.dimension] : 'Unknown'}</TableData>
              <TableData className='max-w-96'>
                <div className='truncate' title={problem.signature.title}>
                  <TableLink to={`/admin/chunks/problems/${problem.uuid}`}>{problem.signature.title}</TableLink>
                </div>
                <div className='text-xs text-(--mantine-color-dimmed)'>
                  {families[problem.signature.family]}
                  {problem.signature.chunks > 1 && `, in ${problem.signature.chunks} chunks`}
                </div>
              </TableData>
              <TableData>
                <VerdictBadge verdict={problem.verdict} />
              </TableData>
              <TableData>{problem.count}</TableData>
              <TableData>
                <FormattedTimestamp timestamp={problem.last_seen} />
              </TableData>
            </TableRow>
          );
        })}
      </Table>

      <ActionBar opened={selected.size > 0}>
        <Button disabled={!place} onClick={() => setPreviewing(true)}>
          {place ? 'Preview deletion' : 'Choose chunks of one dimension to preview'}
        </Button>
        {filter.state !== 'open' && (
          <Button color='gray' loading={running === 'open'} onClick={() => void change('open', 'Reopened.')}>
            Reopen
          </Button>
        )}
        {filter.state !== 'resolved' && (
          <Button
            color='green'
            loading={running === 'resolved'}
            onClick={() => void change('resolved', 'Marked as resolved.')}
          >
            Resolve
          </Button>
        )}
        {filter.state !== 'ignored' && (
          <Button color='gray' loading={running === 'ignored'} onClick={() => void change('ignored', 'Ignored.')}>
            Ignore
          </Button>
        )}
        <Button variant='default' onClick={() => setSelected(new Map())}>
          Clear ({selected.size})
        </Button>
      </ActionBar>

      {place && <PreviewModal opened={previewing} onClose={() => setPreviewing(false)} place={place} chunks={chosen} />}
    </>
  );
}
