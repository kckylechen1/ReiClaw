import React from 'react';
import ReactDOM from 'react-dom/client';
import { BrowserRouter } from 'react-router-dom';
import App from './App';
import { basePath } from './lib/basePath';
import './index.css';

const unsupportedBrowser =
  document.documentElement.getAttribute('data-unsupported-browser') === '1';

if (!unsupportedBrowser) {
  ReactDOM.createRoot(document.getElementById('root')!).render(
    <React.StrictMode>
      {/* basePath is injected by the Rust gateway at serve time for reverse-proxy prefix support. */}
      <BrowserRouter basename={basePath || '/'}>
        <App />
      </BrowserRouter>
    </React.StrictMode>,
  );

  // Never let a development server take over an installed client.
  if (
    import.meta.env.PROD &&
    window.isSecureContext &&
    'serviceWorker' in navigator
  ) {
    navigator.serviceWorker
      .register(`${basePath}/_app/sw.js`, {
        scope: `${basePath}/`,
        updateViaCache: 'none',
      })
      .catch(() => {
        console.warn(
          'ReiClaw could not register its offline screen. Online chat is still available.',
        );
      });
  }
}
