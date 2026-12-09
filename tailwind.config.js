/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{svelte,js,ts}'],
  theme: {
    extend: {
      colors: {
        surface: {
          950: '#090b10',
          900: '#0f131a',
          850: '#141923',
          800: '#1b2230',
          700: '#263042',
        },
        accent: {
          500: '#3b82f6',
          400: '#60a5fa',
        },
      },
    },
  },
  plugins: [],
};