import { render } from 'preact';
import { App } from './App';
import './styles/index.css';
import { bootstrapTokenFromHash } from './lib/api';

// Strip `#token=<key>` from the address bar before first paint.
bootstrapTokenFromHash();

const root = document.getElementById('app');
if (root) {
  render(<App />, root);
}
