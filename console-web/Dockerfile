# syntax=docker/dockerfile:1

FROM node:22-bookworm-slim AS build
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --registry=https://registry.npmjs.org/
COPY index.html tsconfig.json vite.config.ts ./
COPY src ./src
RUN npm run build

FROM nginx:alpine AS runtime
COPY --from=build /app/dist /usr/share/nginx/html/ui
COPY nginx.conf /etc/nginx/nginx.conf.template
COPY docker-entrypoint.sh /usr/local/bin/console-web-entrypoint
RUN chmod +x /usr/local/bin/console-web-entrypoint
ENV DIRECTOR_UPSTREAM=http://fast-relay-director:8080
USER nginx
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/console-web-entrypoint"]
