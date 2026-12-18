import { createApp } from 'vue'
import App from './App.vue'
import { router } from './router'
import { registerPwaServiceWorker } from './utils/pwa'
import './style.css'

createApp(App).use(router).mount('#app')
registerPwaServiceWorker()
