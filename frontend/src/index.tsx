import { faCubes } from '@fortawesome/free-solid-svg-icons';
import { Extension, type ExtensionContext } from 'shared';
import { SUPERUSER } from './api.ts';
import ChunkManagerSettings from './ChunkManagerSettings.tsx';
import Chunks from './Chunks.tsx';
import ServerChunks from './ServerChunks.tsx';

class ChunkManagerExtension extends Extension {
  constructor() {
    super();
    this.cardConfigurationPage = ChunkManagerSettings;
  }

  public initialize(context: ExtensionContext): void {
    context.extensionRegistry.enterRoutes((routes) =>
      routes.addAdminRoute({
        name: 'Chunks',
        icon: faCubes,
        path: '/chunks/*',
        element: Chunks,
        permission: SUPERUSER,
        category: 'infrastructure',
      }),
    );
    context.extensionRegistry.enterPages((pages) =>
      pages.enterAdmin((admin) =>
        admin.enterServers((servers) =>
          servers.enterView((view) =>
            view.enterSubNavigation((navigation) =>
              navigation.addItemInterceptor((items, { server }) => {
                items.push({
                  name: 'Chunks',
                  icon: faCubes,
                  path: '/chunks',
                  element: <ServerChunks serverUuid={server.uuid} />,
                  permission: SUPERUSER,
                });
              }),
            ),
          ),
        ),
      ),
    );
  }
}

export default new ChunkManagerExtension();
