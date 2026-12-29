import { render } from 'preact';
import { App } from './App';
import './styles.css';
import './styles-settings.css';
import './styles-views.css';
import { bootstrapTokenFromHash } from './api';

// Strip `#token=<key>` from the address bar before first paint.
bootstrapTokenFromHash();

const root = document.getElementById('app');
if (root) {
  render(<App />, root);
}
