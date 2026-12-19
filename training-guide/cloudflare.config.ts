import { bindings, defineConfig } from "cf/config";
export default defineConfig({worker:{
 name:"a-site-freefall-guide", entrypoint:"worker.js", compatibilityDate:"2026-11-29", workersDev:false,
 env:{COUNTS:bindings.kv({id:"5fe35beb98e846e189f25c84f016685a"})},
 triggers:["/freefall","/freefall/","/freefall/progress"].map(path=>({type:"fetch" as const,pattern:"a.yash0.in"+path,zone:"yash0.in"}))
}});
