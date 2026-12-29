import type { RedactMode } from '../../lib/types';

export const SAMPLE_TEXT = [
  '请帮我排查上线问题，临时测试凭据如下：',
  'Anthropic Key: sk-ant-api03-demo1234567890abcdef1234',
  'AWS Access Key: AKIAIOSFODNN7EXAMPLE',
  '联系邮箱：alice.chen@acme-corp.io',
  '测试卡号：4532 0151 1283 0366',
  '内部代号：TOPSECRET_PROJECT',
].join('\n');

export const REDACT_MODES: RedactMode[] = ['off', 'redact', 'warn', 'block'];

export type AuditFilter = 'all' | 'secret' | 'email' | 'pii' | 'custom';

export const AUDIT_FILTERS: Array<[AuditFilter, string]> = [
  ['all', '全部'],
  ['secret', '密钥'],
  ['email', '邮箱'],
  ['pii', 'PII'],
  ['custom', '自定义'],
];

const KNOWN_SECRET_KINDS = new Set([
  'PRIVATE_KEY',
  'SSH_PUBLIC_KEY',
  'PICA_KEY',
  'ANTHROPIC_KEY',
  'OPENROUTER_KEY',
  'OPENAI_KEY',
  'HF_TOKEN',
  'GOOGLE_KEY',
  'GITHUB_TOKEN',
  'AWS_KEY',
  'SLACK_TOKEN',
  'STRIPE_KEY',
  'JWT',
  'URL_CREDENTIAL',
  'BEARER_TOKEN',
  'SECRET_ASSIGNMENT',
]);

const KNOWN_PII_KINDS = new Set([
  'CN_ID',
  'CREDIT_CARD',
  'PHONE',
  'PRIVATE_IP',
  'FILE_PATH',
  'INTERNAL_DOMAIN',
]);

export function classifyKind(kind: string): Exclude<AuditFilter, 'all'> {
  const k = (kind || '').trim().toUpperCase();
  if (k === 'EMAIL') return 'email';
  if (
    KNOWN_PII_KINDS.has(k) ||
    k.includes('ID_CARD') ||
    k.includes('BANK_CARD')
  ) {
    return 'pii';
  }
  if (KNOWN_SECRET_KINDS.has(k)) return 'secret';
  return 'custom';
}
