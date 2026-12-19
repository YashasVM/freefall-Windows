import html from "./index.html";
export default {async fetch(request,env){
 if(new URL(request.url).pathname==="/freefall/progress"){
  const row=await env.COUNTS.get("progress","json");
  return Response.json(row?{count:row.count,at:row.at}:null,{headers:{"Cache-Control":"no-store"}});
 }
 return new Response(html,{headers:{"Content-Type":"text/html; charset=utf-8","Permissions-Policy":"microphone=(), camera=()","Cache-Control":"no-cache"}})
}};
