import {
  HomeHero as OriginalHomeHero,
  type HomeHeroProps,
} from '@rspress/core/theme-original';

const demoVideo = (
  <iframe
    className="cafleet-home-demo"
    src="https://www.youtube.com/embed/cHlp1rJcJp4?rel=0"
    aria-label="CAFleet demo video"
    allowFullScreen
  />
);

export function HomeHero(props: HomeHeroProps) {
  return <OriginalHomeHero {...props} image={demoVideo} />;
}

export * from '@rspress/core/theme-original';
