import type { editor } from 'monaco-editor';
import { beforeAll, describe, expect, it, vi } from 'vitest';

const syntaxMocks = vi.hoisted(() => ({
  fetchSyntaxInfo: vi.fn().mockRejectedValue(new Error('desktop core is not ready')),
  refreshSyntaxInfo: vi.fn(),
  getCachedSyntaxInfo: vi.fn(() => null),
}));

vi.mock('./syntaxApi', () => syntaxMocks);

import operatorProvider, { getSnippetsForProtocol } from './operator';

const syntaxInfo = {
  protocols: [
    {
      name: 'reqHeaders',
      category: 'request',
      description: 'Modify request headers',
      value_type: 'headers',
      example: 'example.test reqHeaders://(X-Test=1)',
      aliases: [],
    },
  ],
  template_variables: [],
  patterns: [],
  protocol_aliases: {},
  scripts: {
    request_scripts: [],
    response_scripts: [],
    decode_scripts: [],
    parser_scripts: [],
  },
  filter_specs: [],
};

function modelFor(line: string): editor.ITextModel {
  return {
    isDisposed: () => false,
    getLineContent: () => line,
    getWordUntilPosition: () => ({
      word: 'req',
      startColumn: 7,
      endColumn: 10,
    }),
  } as unknown as editor.ITextModel;
}

beforeAll(async () => {
  // Let the module-level preload finish its deliberate startup failure.
  await Promise.resolve();
  await Promise.resolve();
});

describe('Bifrost operator completion recovery', () => {
  it.each([
    ['shadowsocks', '8388', 'SS'],
    ['trojan', '8443', 'TR'],
  ])('offers only an endpoint and environment profile for %s', (name, port, profile) => {
    const proxy = { ...syntaxInfo.protocols[0], name, value_type: 'proxy_url' };
    expect(getSnippetsForProtocol(proxy, syntaxInfo)).toEqual([
      `${name}://\${1:proxy.example.com}:\${2:${port}}?env=\${3:${profile}}`,
    ]);
    expect(getSnippetsForProtocol({ ...proxy, name: 'proxy' }, syntaxInfo)).toContain(
      'proxy://socks5://${1:ip}:${2:port}',
    );
  });

  it('puts the portable inline block first for response stream scripts', () => {
    const snippets = getSnippetsForProtocol(
      {
        name: 'resStreamScript',
        category: 'response',
        description: 'Transform an SSE stream',
        value_type: 'script_name',
        example: 'example.test resStreamScript://{stream_bridge}',
        aliases: [],
      },
      {
        ...syntaxInfo,
        scripts: {
          ...syntaxInfo.scripts,
          response_scripts: [{ name: 'saved-stream' }],
        },
      },
    );

    expect(snippets[0]).toContain('resStreamScript://{${1:stream_script}}');
    expect(snippets[0]).toContain('```');
    expect(snippets[0]).toContain('stream.onEvent');
    expect(snippets[1]).toBe('resStreamScript://saved-stream');
  });

  it('reloads syntax data when the startup preload failed', async () => {
    syntaxMocks.fetchSyntaxInfo.mockReset().mockResolvedValue(syntaxInfo);

    const result = await operatorProvider.provideCompletionItems(
      modelFor('a.com req'),
      { lineNumber: 1, column: 10 } as never,
      {} as never,
      {} as never,
    );

    expect(syntaxMocks.fetchSyntaxInfo).toHaveBeenCalledTimes(1);
    expect(result?.suggestions).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          label: expect.stringContaining('reqHeaders://'),
          insertText: expect.stringContaining('reqHeaders://'),
        }),
      ]),
    );
  });

  it('does not retry syntax loading for a disposed model', async () => {
    syntaxMocks.fetchSyntaxInfo.mockClear();

    const result = await operatorProvider.provideCompletionItems(
      { isDisposed: () => true } as editor.ITextModel,
      { lineNumber: 1, column: 1 } as never,
      {} as never,
      {} as never,
    );

    expect(syntaxMocks.fetchSyntaxInfo).not.toHaveBeenCalled();
    expect(result?.suggestions).toEqual([]);
  });
});

describe('standalone feature directives', () => {
  async function complete(text: string) {
    const result = await operatorProvider.provideCompletionItems(
      modelFor(text),
      { lineNumber: 1, column: text.length + 1 } as never,
      {} as never,
      {} as never,
    );
    return result?.suggestions.map((item) => item.insertText) ?? [];
  }

  it.each(['enable', 'disable'])('completes %s only on its own line', async (name) => {
    const protocol = { ...syntaxInfo.protocols[0], name, value_type: 'string' };
    expect(getSnippetsForProtocol(protocol, syntaxInfo)).toContain(`${name}://processInfo`);
    expect(await complete(`  ${name}://pro`)).toEqual(['processInfo']);
    expect(await complete(`${name}://sniff,processInfo|`)).toEqual(['subscription', 'autoSelect']);
    expect(await complete(`* ${name}://pro`)).toEqual([]);
    expect(await complete(`domain.test ${name}://`)).toEqual([]);
  });
});
