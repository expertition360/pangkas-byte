import { defineConfig } from 'astro/config'
import starlight from '@astrojs/starlight'

export default defineConfig({
  integrations: [
    starlight({
      title: 'Pangkas Byte',
      description:
        'Local-only desktop disk analyzer and safe cleanup utility for macOS, Linux, and Windows.',
      customCss: ['./src/styles/custom.css'],
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/expertition360/pangkas-byte',
        },
      ],
      sidebar: [
        {
          label: 'Documentation',
          items: [
            { label: 'Overview', slug: 'index' },
            { label: 'Getting started', slug: 'getting-started' },
            { label: 'Architecture', slug: 'architecture' },
          ],
        },
      ],
    }),
  ],
})
